//! The application state entity: the document (`timeline::Editor`), session
//! state (playhead, selection, zoom, scroll), media services and transient
//! UI state (drag, hover, context menu, status message).
//!
//! Every document mutation goes through [`AppState::apply`], which calls
//! `Editor::apply`; the timeline is never mutated directly.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::*;
use media::{AudioEngine, AudioSegment, FrameServer, ReadyCallback, Thumbnailer};
use timeline::{
    ClipId, ClipTemplate, Command, EditError, Editor, Frame, MediaInfo, Outcome, SessionState, Timeline,
    TrackId,
};

use crate::context_menu::ContextMenu;
use crate::images::ImageCache;
use crate::theme;
use crate::timeline_view::{Drag, Hover};

/// Preview decode box (frames are scaled down to fit).
const PREVIEW_MAX_W: u32 = 1280;
const PREVIEW_MAX_H: u32 = 720;
/// Thumbnail height in the timeline.
pub const THUMB_H: u32 = 48;
const MESSAGE_SECS: u64 = 5;

/// A lazily constructed media service. Construction failures (an `Err`, or
/// a panic from the backend) disable the service for the session instead of
/// taking the UI down; the editor keeps working without it.
pub enum Slot<T> {
    Untried,
    Unavailable,
    Ready(T),
}

impl<T> Slot<T> {
    fn get_or_init(&mut self, what: &str, init: impl FnOnce() -> anyhow::Result<T>) -> Option<&T> {
        if matches!(self, Slot::Untried) {
            *self = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(init)) {
                Ok(Ok(v)) => Slot::Ready(v),
                Ok(Err(e)) => {
                    eprintln!("{what} unavailable: {e:#}");
                    Slot::Unavailable
                }
                Err(_) => {
                    eprintln!("{what} unavailable: media backend panicked during construction");
                    Slot::Unavailable
                }
            };
        }
        self.get()
    }

    fn get(&self) -> Option<&T> {
        match self {
            Slot::Ready(v) => Some(v),
            _ => None,
        }
    }
}

/// Lazily constructed media services. They are only created when actually
/// needed (there is a clip to show/play), so the app works without touching
/// the media backend when the timeline is empty.
pub struct MediaServices {
    on_ready: ReadyCallback,
    frame_server: Slot<FrameServer>,
    frame_rate: timeline::FrameRate,
    thumbnailer: Slot<Thumbnailer>,
    audio: Slot<AudioEngine>,
}

impl MediaServices {
    fn new(on_ready: ReadyCallback) -> Self {
        Self {
            on_ready,
            frame_server: Slot::Untried,
            frame_rate: Default::default(),
            thumbnailer: Slot::Untried,
            audio: Slot::Untried,
        }
    }

    /// Frame server for the project rate (recreated if the rate changes).
    pub fn frame_server(&mut self, rate: timeline::FrameRate) -> Option<&FrameServer> {
        if self.frame_rate != rate && matches!(self.frame_server, Slot::Ready(_)) {
            self.frame_server = Slot::Untried;
        }
        self.frame_rate = rate;
        let on_ready = self.on_ready.clone();
        self.frame_server.get_or_init("preview decoder", || {
            Ok(FrameServer::new(
                rate,
                PREVIEW_MAX_W,
                PREVIEW_MAX_H,
                on_ready,
            ))
        })
    }

    pub fn existing_frame_server(&self) -> Option<&FrameServer> {
        self.frame_server.get()
    }

    pub fn thumbnailer(&mut self) -> Option<&Thumbnailer> {
        let on_ready = self.on_ready.clone();
        self.thumbnailer
            .get_or_init("thumbnailer", || Ok(Thumbnailer::new(THUMB_H, on_ready)))
    }

    pub fn audio(&mut self) -> Option<&AudioEngine> {
        let on_ready = self.on_ready.clone();
        self.audio
            .get_or_init("audio output", || AudioEngine::new(on_ready))
    }

    pub fn existing_audio(&self) -> Option<&AudioEngine> {
        self.audio.get()
    }
}

struct PlayClock {
    started: Instant,
    from_s: f64,
    /// Audio engine drives the clock (there are audio segments).
    audio_master: bool,
}

pub struct StatusMessage {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

pub struct AppState {
    pub editor: Editor,
    pub playhead: Frame,
    pub playing: bool,
    clock: Option<PlayClock>,
    pub selected_clips: Vec<ClipId>,
    /// Gap selected by clicking it; Delete/Backspace or the context menu
    /// closes it. Mutually exclusive with `selected_clips`.
    pub selected_gap: Option<timeline::Gap>,
    pub selected_track: Option<TrackId>,
    /// Clips copied with Cmd+C/Cmd+X, relative to the earliest one. Holds
    /// media ids and frames of the current document, so it is cleared when
    /// a project is opened or the frame rate changes.
    pub clipboard: Vec<ClipTemplate>,
    /// Timeline zoom.
    pub pps: f64,
    /// Horizontal scroll in pixels (timeline x of the left lane edge).
    pub scroll_x: f64,
    /// Vertical scroll of the track area in pixels.
    pub scroll_y: f64,
    pub media: MediaServices,
    pub images: ImageCache,
    pub message: Option<StatusMessage>,
    message_task: Option<Task<()>>,
    pub project_path: Option<PathBuf>,
    pub focus: FocusHandle,
    pub drag: Drag,
    pub hover: Hover,
    pub context_menu: Option<ContextMenu>,
    /// Bounds of the timeline canvas (ruler + lanes), updated every paint.
    pub tl_bounds: Bounds<Pixels>,
    pub checkerboard: bool,
    /// Last frame shown per track, kept on screen while playback waits for
    /// the next clip's first frame (see `preview.rs`).
    pub preview_hold: std::collections::HashMap<TrackId, (Arc<media::VideoFrame>, Instant)>,
    pub pending_imports: usize,
    /// Open Project Settings sheet (unsaved draft), if any.
    pub settings: Option<crate::settings_view::SettingsDraft>,
    pub settings_focus: FocusHandle,
    /// Frame rate `playhead` is expressed in; when the document's rate
    /// changes (settings, undo, load) the playhead is converted.
    playhead_rate: timeline::FrameRate,
    /// Picks proxy-or-original for picture decoding.
    pub proxies: crate::proxies::ProxyResolver,
    pub proxy_job: Option<crate::proxies::ProxyJob>,
    pub export_job: Option<crate::export::ExportJob>,
    pub last_export: Option<timeline::protocol::ExportResult>,
    /// Folder of the last export, offered again by the save panel.
    pub last_export_dir: Option<PathBuf>,
    pub proxy_dialog: Option<crate::proxies::ProxyDraft>,
    pub proxy_focus: FocusHandle,
    /// Color panel state (open, scope, uncommitted drag).
    pub color: crate::color_panel::ColorPanel,
    /// Colour-corrected preview frames.
    pub grade_cache: crate::preview::GradeCache,
    /// Focus of the Color panel's hex field.
    pub color_hex_focus: FocusHandle,
    /// The preview canvas (window coordinates) and its layers as last
    /// painted, bottom first: ungraded frame and its corrections. Used by
    /// the eyedropper.
    pub preview_bounds: Bounds<Pixels>,
    pub pick_layers: Vec<(Arc<media::VideoFrame>, Vec<timeline::ColorCorrection>)>,
    _tasks: Vec<Task<()>>,
}

impl AppState {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);

        // Background → UI bridge for media readiness. A bounded(1) channel
        // coalesces bursts of notifications into one re-render.
        let (ready_tx, ready_rx) = async_channel::bounded::<()>(1);
        let on_ready: ReadyCallback = Arc::new(move || {
            let _ = ready_tx.try_send(());
        });
        let ready_task = cx.spawn(async move |this, cx| {
            while ready_rx.recv().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });

        let control_task = crate::control::start(cx);

        Self {
            editor: Editor::new(Timeline::default()),
            playhead: 0,
            playing: false,
            clock: None,
            selected_clips: Vec::new(),
            selected_gap: None,
            selected_track: None,
            clipboard: Vec::new(),
            pps: 100.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            media: MediaServices::new(on_ready),
            images: ImageCache::default(),
            message: None,
            message_task: None,
            project_path: None,
            focus,
            drag: Drag::None,
            hover: Hover::None,
            context_menu: None,
            tl_bounds: Bounds::default(),
            checkerboard: true,
            preview_hold: Default::default(),
            pending_imports: 0,
            settings: None,
            settings_focus: cx.focus_handle(),
            playhead_rate: Timeline::default().frame_rate,
            proxies: Default::default(),
            proxy_job: None,
            export_job: None,
            last_export: None,
            last_export_dir: None,
            proxy_dialog: None,
            proxy_focus: cx.focus_handle(),
            color: Default::default(),
            grade_cache: Default::default(),
            color_hex_focus: cx.focus_handle(),
            preview_bounds: Bounds::default(),
            pick_layers: Vec::new(),
            _tasks: vec![ready_task, control_task],
        }
    }

    pub fn timeline(&self) -> &Timeline {
        self.editor.timeline()
    }

    // ------------------------------------------------------------------
    // Messages
    // ------------------------------------------------------------------

    pub fn set_message(&mut self, text: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        let text = text.into();
        if error {
            eprintln!("error: {text}");
        }
        self.message = Some(StatusMessage {
            text,
            error,
            at: Instant::now(),
        });
        self.message_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(MESSAGE_SECS))
                .await;
            this.update(cx, |s, cx| {
                if s.message
                    .as_ref()
                    .is_some_and(|m| m.at.elapsed() >= Duration::from_secs(MESSAGE_SECS))
                {
                    s.message = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn info(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.set_message(text, false, cx);
    }

    pub fn error(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.set_message(text, true, cx);
    }

    // ------------------------------------------------------------------
    // Editing (the only path that mutates the document)
    // ------------------------------------------------------------------

    /// Applies an edit through `Editor::apply`. Errors are shown in the
    /// status line and returned.
    pub fn apply(&mut self, cmd: Command, cx: &mut Context<Self>) -> Result<Outcome, EditError> {
        let result = self.editor.apply(&cmd);
        match &result {
            Ok(_) => self.after_document_change(cx),
            Err(e) => self.error(format!("Edit failed: {e}"), cx),
        }
        cx.notify();
        result
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        let ok = self.editor.undo();
        if ok {
            self.after_document_change(cx);
            self.info("Undo", cx);
        } else {
            self.info("Nothing to undo", cx);
        }
        ok
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        let ok = self.editor.redo();
        if ok {
            self.after_document_change(cx);
            self.info("Redo", cx);
        } else {
            self.info("Nothing to redo", cx);
        }
        ok
    }

    /// Keeps session state consistent with the document after any change.
    fn after_document_change(&mut self, cx: &mut Context<Self>) {
        let rate = self.editor.timeline().frame_rate;
        if rate != self.playhead_rate {
            self.playhead = timeline::settings::convert_frame(self.playhead, self.playhead_rate, rate);
            self.playhead_rate = rate;
            self.clipboard.clear();
            if let Drag::Clip(_) = self.drag {
                self.drag = Drag::None;
            }
        }
        let tl = self.editor.timeline();
        self.proxies.enabled = tl.use_proxies;
        self.selected_clips.retain(|id| tl.clip(*id).is_ok());
        // A selected gap survives only if it still exists exactly.
        if let Some(gap) = self.selected_gap {
            if !tl.gaps(gap.track).unwrap_or_default().contains(&gap) {
                self.selected_gap = None;
            }
        }
        if let Some(t) = self.selected_track {
            if tl.track(t).is_err() {
                self.selected_track = None;
            }
        }
        if self.selected_track.is_none() {
            self.selected_track = tl.tracks.first().map(|t| t.id);
        }
        if let Drag::Clip(d) = &self.drag {
            if tl.clip(d.clip).is_err() {
                self.drag = Drag::None;
            }
        }
        // A colour drag on something that was removed (undo, socket) ends.
        if let Some((target, _)) = &self.color.live {
            let gone = match target {
                crate::color_panel::GradeTarget::Clip(c) => tl.clip(*c).is_err(),
                crate::color_panel::GradeTarget::Media(m) => tl.media(*m).is_err(),
            };
            if gone {
                self.color.live = None;
                self.color.drag = None;
            }
        }
        if self.playing {
            self.restart_playback();
        }
        self.clamp_view();
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Higher-level edits used by the UI
    // ------------------------------------------------------------------

    /// Closes a gap: every later clip on its track shifts left.
    pub fn close_gap(&mut self, gap: timeline::Gap, cx: &mut Context<Self>) {
        if self.apply(Command::DeleteGap { track: gap.track, frame: gap.start }, cx).is_ok() {
            self.selected_gap = None;
            let fr = self.timeline().frame_rate;
            self.info(
                format!("Closed gap of {} frames ({:.2}s)", gap.len(), fr.frame_to_seconds(gap.len())),
                cx,
            );
        }
    }

    pub fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(gap) = self.selected_gap {
            self.close_gap(gap, cx);
            return;
        }
        if self.selected_clips.is_empty() {
            self.info("No clips selected", cx);
            return;
        }
        let commands = self
            .selected_clips
            .iter()
            .map(|c| Command::DeleteClip { clip: *c })
            .collect::<Vec<_>>();
        let n = commands.len();
        if self.apply(Command::Batch { commands }, cx).is_ok() {
            self.selected_clips.clear();
            self.info(
                format!("Deleted {n} clip{}", if n == 1 { "" } else { "s" }),
                cx,
            );
        }
    }

    /// Splits the selected clips under the playhead, or the clip under the
    /// playhead on the selected track.
    pub fn split_at_playhead(&mut self, cx: &mut Context<Self>) {
        let at = self.playhead;
        let tl = self.editor.timeline();
        let mut targets: Vec<ClipId> = self
            .selected_clips
            .iter()
            .filter_map(|id| tl.clip(*id).ok())
            .filter(|c| at > c.start && at < c.end())
            .map(|c| c.id)
            .collect();
        if targets.is_empty() {
            if let Some(track) = self.selected_track.and_then(|t| tl.track(t).ok()) {
                if let Some(c) = track.clips.iter().find(|c| at > c.start && at < c.end()) {
                    targets.push(c.id);
                }
            }
        }
        if targets.is_empty() {
            self.info(
                "Nothing to split at the playhead (select a clip under it)",
                cx,
            );
            return;
        }
        let commands = targets
            .iter()
            .map(|c| Command::SplitClip { clip: *c, at })
            .collect();
        if self.apply(Command::Batch { commands }, cx).is_ok() {
            self.info(
                format!("Split at {}", self.timeline().frame_rate.timecode(at)),
                cx,
            );
        }
    }

    /// Copies the selected clips to the clipboard. Returns how many.
    pub fn copy_selected(&mut self, cx: &mut Context<Self>) -> usize {
        let tl = self.editor.timeline();
        let clips = self
            .selected_clips
            .iter()
            .filter_map(|id| Some((tl.locate(*id).ok()?.0, tl.clip(*id).ok()?)));
        let templates = ClipTemplate::from_clips(clips);
        let n = templates.len();
        if n == 0 {
            self.info("No clips selected", cx);
        } else {
            self.clipboard = templates;
            self.info(format!("Copied {n} clip{}", plural(n)), cx);
        }
        n
    }

    /// Copies the selected clips, then deletes them (one undo step).
    pub fn cut_selected(&mut self, cx: &mut Context<Self>) {
        let n = self.copy_selected(cx);
        if n == 0 {
            return;
        }
        let commands = self.selected_clips.iter().map(|c| Command::DeleteClip { clip: *c }).collect();
        if self.apply(Command::Batch { commands }, cx).is_ok() {
            self.selected_clips.clear();
            self.info(format!("Cut {n} clip{}", plural(n)), cx);
        }
    }

    /// Pastes the clipboard at the playhead on the selected track,
    /// overwriting what is there. The pasted clips become the selection and
    /// the playhead moves to their end, so repeated pastes line up.
    pub fn paste_at_playhead(&mut self, cx: &mut Context<Self>) {
        if self.clipboard.is_empty() {
            self.info("Clipboard is empty (copy clips with Cmd+C)", cx);
            return;
        }
        let tl = self.editor.timeline();
        let Some(track) = self.selected_track.filter(|t| tl.track(*t).is_ok()).or(tl.tracks.first().map(|t| t.id))
        else {
            self.info("Add a track to paste into", cx);
            return;
        };
        let start = self.playhead;
        let end = start + self.clipboard.iter().map(|t| t.offset + t.duration).max().unwrap_or(0);
        let cmd = Command::PasteClips { track, start, clips: self.clipboard.clone() };
        if let Ok(Outcome::Clips { clips }) = self.apply(cmd, cx) {
            let n = clips.len();
            self.selected_clips = clips;
            self.selected_gap = None;
            self.selected_track = Some(track);
            self.seek(end, cx);
            self.ensure_playhead_visible();
            self.info(format!("Pasted {n} clip{}", plural(n)), cx);
        }
    }

    /// Switches proxy playback on or off (one undo step); the proxies stay
    /// attached and on disk.
    pub fn toggle_proxies(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.timeline().use_proxies;
        if self.apply(Command::SetUseProxies { enabled }, cx).is_ok() {
            self.info(if enabled { "Using proxies" } else { "Proxies off: playing the original files" }, cx);
        }
    }

    pub fn add_track(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if let Ok(Outcome::Track { track }) =
            self.apply(Command::AddTrack { name: None, index }, cx)
        {
            self.selected_track = Some(track);
        }
    }

    // ------------------------------------------------------------------
    // Import
    // ------------------------------------------------------------------

    /// Imports files (probing on a background thread). `.vproj` files are
    /// opened as projects instead.
    pub fn import_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let (projects, files): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("vproj"))
        });
        if let Some(p) = projects.into_iter().next() {
            let _ = self.load_project(&p, cx);
        }
        if files.is_empty() {
            return;
        }
        self.pending_imports += files.len();
        self.info(
            format!(
                "Importing {} file{}…",
                files.len(),
                if files.len() == 1 { "" } else { "s" }
            ),
            cx,
        );
        let probe_task = cx.background_executor().spawn(async move {
            files
                .into_iter()
                .map(|p| {
                    let r = probe_safely(&p);
                    (p, r)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let results = probe_task.await;
            this.update(cx, |s, cx| s.finish_import(results, cx)).ok();
        })
        .detach();
    }

    fn finish_import(
        &mut self,
        results: Vec<(PathBuf, Result<MediaInfo, String>)>,
        cx: &mut Context<Self>,
    ) {
        self.pending_imports = self.pending_imports.saturating_sub(results.len());
        let mut ok = 0;
        let mut errors = Vec::new();
        for (path, r) in results {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match r.and_then(|info| {
                let track = self
                    .selected_track
                    .filter(|t| self.timeline().track(*t).is_ok());
                self.import_info(info, track, None, true, cx)
            }) {
                Ok(_) => ok += 1,
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
        if errors.is_empty() {
            self.info(
                format!("Imported {ok} file{}", if ok == 1 { "" } else { "s" }),
                cx,
            );
        } else {
            self.error(format!("Import failed — {}", errors.join("; ")), cx);
        }
    }

    /// Registers probed media and optionally places it. `track` defaults to
    /// the first track (created if none); `start` defaults to the end of
    /// that track.
    pub fn import_info(
        &mut self,
        info: MediaInfo,
        track: Option<TrackId>,
        start: Option<Frame>,
        place: bool,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        if let Some(t) = track {
            self.timeline().track(t).map_err(|e| e.to_string())?;
        }
        let was_empty = self.timeline().duration() == 0;
        let has_audio = info.has_audio;
        let path = info.path.clone();
        let media = match self
            .apply(Command::AddMedia { info }, cx)
            .map_err(|e| e.to_string())?
        {
            Outcome::Media { media } => media,
            other => return Ok(other),
        };
        if has_audio {
            if let Some(a) = self.media.existing_audio() {
                a.preload(&path);
            }
        }
        if !place && track.is_none() {
            return Ok(Outcome::Media { media });
        }
        let track = match track.or_else(|| self.timeline().tracks.first().map(|t| t.id)) {
            Some(t) => t,
            None => match self
                .apply(
                    Command::AddTrack {
                        name: None,
                        index: None,
                    },
                    cx,
                )
                .map_err(|e| e.to_string())?
            {
                Outcome::Track { track } => track,
                _ => return Err("could not create a track".into()),
            },
        };
        let start = match start {
            Some(s) => s,
            None => self
                .timeline()
                .track(track)
                .map_err(|e| e.to_string())?
                .end(),
        };
        let clip = self
            .apply(
                Command::AddClip {
                    track,
                    media,
                    start,
                    source_in: 0,
                    duration: None,
                },
                cx,
            )
            .map_err(|e| e.to_string())?;
        if self.selected_track.is_none() {
            self.selected_track = Some(track);
        }
        if was_empty {
            self.zoom_to_fit();
        }
        Ok(Outcome::Batch {
            outcomes: vec![Outcome::Media { media }, clip],
        })
    }

    // ------------------------------------------------------------------
    // Projects
    // ------------------------------------------------------------------

    pub fn save_project(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(), String> {
        let r = std::fs::write(path, self.editor.to_json())
            .map_err(|e| format!("cannot write {}: {e}", path.display()));
        match &r {
            Ok(()) => {
                self.project_path = Some(path.to_path_buf());
                crate::recent::add(path, cx);
                self.info(format!("Saved {}", path.display()), cx);
            }
            Err(e) => self.error(e.clone(), cx),
        }
        r
    }

    pub fn load_project(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(), String> {
        let r = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
            .and_then(|json| Editor::from_json(&json).map_err(|e| format!("invalid project: {e}")))
            .and_then(|ed| {
                self.editor
                    .replace(ed.timeline().clone())
                    .map_err(|e| e.to_string())
            });
        match &r {
            Ok(()) => {
                self.pause(cx);
                self.project_path = Some(path.to_path_buf());
                crate::recent::add(path, cx);
                self.selected_clips.clear();
                self.selected_gap = None;
                self.selected_track = None;
                self.clipboard.clear();
                self.playhead = 0;
                self.scroll_x = 0.0;
                self.scroll_y = 0.0;
                self.after_document_change(cx);
                self.zoom_to_fit();
                self.info(format!("Opened {}", path.display()), cx);
            }
            Err(e) => self.error(e.clone(), cx),
        }
        cx.notify();
        r
    }

    // ------------------------------------------------------------------
    // Playback
    // ------------------------------------------------------------------

    pub fn audio_segments(&self) -> Vec<AudioSegment> {
        let tl = self.timeline();
        let fr = tl.frame_rate;
        let mut out = Vec::new();
        for t in tl.tracks.iter().filter(|t| !t.muted) {
            for c in t.clips.iter().filter(|c| c.has_audio()) {
                let Ok(m) = tl.media(c.media) else { continue };
                out.push(AudioSegment {
                    path: m.info.path.clone(),
                    timeline_start_s: fr.frame_to_seconds(c.start),
                    source_in_s: fr.frame_to_seconds(c.source_in),
                    duration_s: fr.frame_to_seconds(c.duration),
                    gain: 1.0,
                });
            }
        }
        out
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.playing {
            self.pause(cx)
        } else {
            self.play(cx)
        }
    }

    pub fn play(&mut self, cx: &mut Context<Self>) {
        if self.playing {
            return;
        }
        let dur = self.timeline().duration();
        if dur == 0 {
            self.info("Nothing to play", cx);
            return;
        }
        if self.playhead >= dur {
            self.playhead = 0;
        }
        self.playing = true;
        self.restart_playback();
        cx.notify();
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        if !self.playing {
            return;
        }
        self.tick();
        self.playing = false;
        self.clock = None;
        if let Some(a) = self.media.existing_audio() {
            a.stop();
        }
        if let Some(fs) = self.media.existing_frame_server() {
            fs.set_playing(false);
        }
        cx.notify();
    }

    /// (Re)starts the clock and audio from the current playhead. Called on
    /// play, seek while playing, and any edit while playing.
    fn restart_playback(&mut self) {
        let fr = self.timeline().frame_rate;
        let from_s = fr.frame_to_seconds(self.playhead);
        let segments = self.audio_segments();
        let has_pictures = self
            .timeline()
            .tracks
            .iter()
            .any(|t| t.clips.iter().any(|c| c.has_picture()));
        let mut audio_master = false;
        if segments.is_empty() {
            if let Some(a) = self.media.existing_audio() {
                a.stop();
            }
        } else if let Some(a) = self.media.audio() {
            a.play(segments, from_s);
            audio_master = true;
        }
        if has_pictures {
            if let Some(fs) = self.media.frame_server(fr) {
                fs.set_playing(true);
            }
        }
        self.clock = Some(PlayClock {
            started: Instant::now(),
            from_s,
            audio_master,
        });
    }

    /// Advances the playhead from the master clock. Called every rendered
    /// frame while playing.
    pub fn tick(&mut self) {
        if !self.playing {
            return;
        }
        let Some(clock) = &self.clock else { return };
        let wall = clock.from_s + clock.started.elapsed().as_secs_f64();
        let pos = if clock.audio_master {
            self.media
                .existing_audio()
                .and_then(|a| a.position_s())
                .unwrap_or(wall)
        } else {
            wall
        };
        let fr = self.timeline().frame_rate;
        let frame = fr.seconds_to_frame_floor(pos).max(0);
        let dur = self.timeline().duration();
        if frame >= dur {
            self.playhead = dur;
            self.playing = false;
            self.clock = None;
            if let Some(a) = self.media.existing_audio() {
                a.stop();
            }
            if let Some(fs) = self.media.existing_frame_server() {
                fs.set_playing(false);
            }
        } else {
            self.playhead = frame;
        }
        self.autoscroll_to_playhead();
    }

    pub fn seek(&mut self, frame: Frame, cx: &mut Context<Self>) {
        self.playhead = frame.max(0);
        if self.playing {
            self.restart_playback();
        }
        cx.notify();
    }

    pub fn step(&mut self, delta: Frame, cx: &mut Context<Self>) {
        self.seek(self.playhead + delta, cx);
        self.ensure_playhead_visible();
    }

    // ------------------------------------------------------------------
    // View (zoom / scroll)
    // ------------------------------------------------------------------

    pub fn lane_width(&self) -> f64 {
        let w = f64::from(self.tl_bounds.size.width);
        if w > 10.0 { w } else { 900.0 }
    }

    pub fn lanes_height(&self) -> f64 {
        let h = f64::from(self.tl_bounds.size.height) - theme::RULER_H as f64;
        if h > 10.0 { h } else { 300.0 }
    }

    pub fn min_pps(&self) -> f64 {
        let dur_s = self
            .timeline()
            .frame_rate
            .frame_to_seconds(self.timeline().duration());
        self.lane_width() / (dur_s * 1.05).max(10.0)
    }

    pub fn max_pps(&self) -> f64 {
        200.0 * self.timeline().frame_rate.as_f64()
    }

    pub fn clamp_view(&mut self) {
        let (lo, hi) = (self.min_pps(), self.max_pps());
        self.pps = self.pps.clamp(lo.min(hi), hi);
        let fr = self.timeline().frame_rate;
        let end = self.timeline().duration().max(self.playhead);
        let content = fr.frame_to_seconds(end) * self.pps;
        let max_x = (content - self.lane_width() * 0.5).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, max_x);
        let tracks_h = self.timeline().tracks.len() as f64 * theme::TRACK_H as f64;
        let max_y = (tracks_h - self.lanes_height() + 20.0).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_y);
    }

    /// Sets zoom keeping timeline time under lane-relative x `anchor_x`.
    pub fn zoom_to(&mut self, pps: f64, anchor_x: f64) {
        let t = (anchor_x + self.scroll_x) / self.pps;
        let (lo, hi) = (self.min_pps(), self.max_pps());
        self.pps = pps.clamp(lo.min(hi), hi);
        self.scroll_x = (t * self.pps - anchor_x).max(0.0);
        self.clamp_view();
    }

    /// Keyboard zoom: anchored at the playhead if visible, else the center.
    pub fn zoom_by(&mut self, factor: f64) {
        let fr = self.timeline().frame_rate;
        let ph_x = fr.frame_to_seconds(self.playhead) * self.pps - self.scroll_x;
        let anchor = if ph_x >= 0.0 && ph_x <= self.lane_width() {
            ph_x
        } else {
            self.lane_width() / 2.0
        };
        self.zoom_to(self.pps * factor, anchor);
    }

    pub fn zoom_to_fit(&mut self) {
        self.pps = self.min_pps();
        self.scroll_x = 0.0;
        self.clamp_view();
    }

    fn playhead_x(&self) -> f64 {
        self.timeline().frame_rate.frame_to_seconds(self.playhead) * self.pps - self.scroll_x
    }

    /// While playing: page the view so the playhead stays visible.
    fn autoscroll_to_playhead(&mut self) {
        let x = self.playhead_x();
        let w = self.lane_width();
        if x > w - 30.0 || x < 0.0 {
            self.scroll_x = (self.scroll_x + x - w * 0.1).max(0.0);
        }
    }

    pub fn ensure_playhead_visible(&mut self) {
        let x = self.playhead_x();
        let w = self.lane_width();
        if x < 0.0 {
            self.scroll_x = (self.scroll_x + x - 40.0).max(0.0);
        } else if x > w - 20.0 {
            self.scroll_x += x - w + 60.0;
        }
    }

    // ------------------------------------------------------------------
    // Session state (control protocol)
    // ------------------------------------------------------------------

    pub fn session_state(&self) -> SessionState {
        SessionState {
            playhead: self.playhead,
            playing: self.playing,
            selected_clips: self.selected_clips.clone(),
            selected_gap: self.selected_gap,
            selected_track: self.selected_track,
            pixels_per_second: self.pps,
            revision: self.editor.revision(),
            can_undo: self.editor.can_undo(),
            can_redo: self.editor.can_redo(),
            proxy_job: self.proxy_job.as_ref().map(|j| j.status.clone()),
            export_job: self.export_job.as_ref().map(|j| j.status.clone()),
            last_export: self.last_export.clone(),
        }
    }
}

/// `media::probe`, turning panics into errors so a backend failure never
/// takes the UI down.
pub fn probe_safely(path: &Path) -> Result<MediaInfo, String> {
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    match std::panic::catch_unwind(|| media::probe(path)) {
        Ok(Ok(info)) => Ok(info),
        Ok(Err(e)) => Err(format!("{e:#}")),
        Err(_) => Err("media backend panicked while probing".into()),
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}
