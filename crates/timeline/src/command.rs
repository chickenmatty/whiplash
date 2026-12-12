//! Serializable editing commands and the [`Editor`] that applies them with
//! undo/redo.
//!
//! Every edit the UI performs goes through [`Editor::apply`], and the same
//! [`Command`] values are accepted as JSON over the app's control socket and
//! by the `vectl` CLI. This is what keeps UI and programmatic editing
//! consistent: there is exactly one code path.
//!
//! JSON shape: `{"op": "move_clip", "clip": 12, "track": 3, "start": 90}`.

use serde::{Deserialize, Serialize};

use crate::color::ColorCorrection;
use crate::model::*;
use crate::time::Frame;
use crate::timeline::{EditError, EditResult, Timeline};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    /// Register already-probed media (importing a path is handled one level
    /// up, see `protocol::Request::Import`).
    AddMedia { info: MediaInfo },
    AddTrack { #[serde(default)] name: Option<String>, #[serde(default)] index: Option<usize> },
    RemoveTrack { track: TrackId },
    MoveTrack { track: TrackId, index: usize },
    SetTrackMuted { track: TrackId, muted: bool },
    SetTrackHidden { track: TrackId, hidden: bool },
    AddClip {
        track: TrackId,
        media: MediaId,
        start: Frame,
        #[serde(default)]
        source_in: Frame,
        #[serde(default)]
        duration: Option<Frame>,
    },
    DeleteClip { clip: ClipId },
    MoveClip { clip: ClipId, track: TrackId, start: Frame },
    TrimStart { clip: ClipId, start: Frame },
    TrimEnd { clip: ClipId, end: Frame },
    SetDuration { clip: ClipId, duration: Frame },
    SplitClip { clip: ClipId, at: Frame },
    SeparateAudio { clip: ClipId },
    /// Copy of `clip` (same source window) placed at `start` on `track`.
    /// Fails on overlap, like `move_clip`.
    DuplicateClip { clip: ClipId, track: TrackId, start: Frame },
    /// Places clipboard clips at `start` on `track` (and the tracks below it
    /// for `track_offset > 0`, creating missing ones), overwriting whatever
    /// is in their way: covered clips are removed, partly covered ones
    /// trimmed or split.
    PasteClips { track: TrackId, start: Frame, clips: Vec<ClipTemplate> },
    DeleteGap { track: TrackId, frame: Frame },
    DeleteAllGapsInTrack { track: TrackId },
    DeleteAllGaps,
    /// Change canvas size, frame rate and/or export encoding. Changing the
    /// frame rate re-times every clip (see `settings` module).
    /// `{"op":"set_project_settings","width":1280,"frame_rate":{"num":25,"den":1}}`
    SetProjectSettings {
        #[serde(flatten)]
        change: crate::settings::SettingsChange,
    },
    /// Use proxies for preview and thumbnails (`true`, the default) or
    /// play from the originals; attached proxies are kept either way.
    SetUseProxies { enabled: bool },
    /// Set a clip's colour correction (`null` or `{}` removes it). Works on
    /// video, image and adjustment-layer clips.
    SetClipColor { clip: ClipId, #[serde(default)] color: Option<ColorCorrection> },
    /// Set the colour correction of a video or image source, applied to
    /// every clip of it before the clip's own (`null` removes it).
    SetMediaColor { media: MediaId, #[serde(default)] color: Option<ColorCorrection> },
    /// Add an adjustment layer at `start` (default 5 s long): on `track` if
    /// given, else on a new track inserted at `index` (default 0, the top).
    AddAdjustmentLayer {
        #[serde(default)]
        track: Option<TrackId>,
        #[serde(default)]
        index: Option<usize>,
        start: Frame,
        #[serde(default)]
        duration: Option<Frame>,
        #[serde(default)]
        color: Option<ColorCorrection>,
    },
    /// Attach a proxy file to a video media item (`null` detaches it).
    SetMediaProxy { media: MediaId, #[serde(default)] proxy: Option<Proxy> },
    /// Apply several commands atomically (all or nothing, one undo step).
    Batch { commands: Vec<Command> },
}

/// What a successful command produced (new ids etc.).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Outcome {
    None,
    Media { media: MediaId },
    Track { track: TrackId },
    Clip { clip: ClipId },
    Split { left: ClipId, right: ClipId },
    Clips { clips: Vec<ClipId> },
    Gap { gap: Gap },
    Count { count: usize },
    Batch { outcomes: Vec<Outcome> },
}

impl Command {
    /// Applies the command directly to a timeline (no history). On error the
    /// timeline is left unchanged.
    pub fn apply_to(&self, tl: &mut Timeline) -> EditResult<Outcome> {
        use Command::*;
        Ok(match self {
            AddMedia { info } => Outcome::Media { media: tl.add_media(info.clone()) },
            AddTrack { name, index } => Outcome::Track { track: tl.add_track(name.clone(), *index) },
            RemoveTrack { track } => {
                tl.remove_track(*track)?;
                Outcome::None
            }
            MoveTrack { track, index } => {
                tl.move_track(*track, *index)?;
                Outcome::None
            }
            SetTrackMuted { track, muted } => {
                tl.set_track_muted(*track, *muted)?;
                Outcome::None
            }
            SetTrackHidden { track, hidden } => {
                tl.set_track_hidden(*track, *hidden)?;
                Outcome::None
            }
            AddClip { track, media, start, source_in, duration } => {
                Outcome::Clip { clip: tl.add_clip_from(*track, *media, *start, *source_in, *duration)? }
            }
            DeleteClip { clip } => {
                tl.delete_clip(*clip)?;
                Outcome::None
            }
            MoveClip { clip, track, start } => {
                tl.move_clip(*clip, *track, *start)?;
                Outcome::None
            }
            TrimStart { clip, start } => {
                tl.trim_start(*clip, *start)?;
                Outcome::None
            }
            TrimEnd { clip, end } => {
                tl.trim_end(*clip, *end)?;
                Outcome::None
            }
            SetDuration { clip, duration } => {
                tl.set_duration(*clip, *duration)?;
                Outcome::None
            }
            SplitClip { clip, at } => {
                let (left, right) = tl.split_clip(*clip, *at)?;
                Outcome::Split { left, right }
            }
            SeparateAudio { clip } => Outcome::Clip { clip: tl.separate_audio(*clip)? },
            DuplicateClip { clip, track, start } => Outcome::Clip { clip: tl.duplicate_clip(*clip, *track, *start)? },
            PasteClips { track, start, clips } => Outcome::Clips { clips: tl.paste_clips(*track, *start, clips)? },
            DeleteGap { track, frame } => Outcome::Gap { gap: tl.delete_gap(*track, *frame)? },
            DeleteAllGapsInTrack { track } => Outcome::Count { count: tl.delete_all_gaps_in_track(*track)? },
            DeleteAllGaps => Outcome::Count { count: tl.delete_all_gaps() },
            SetUseProxies { enabled } => {
                tl.set_use_proxies(*enabled);
                Outcome::None
            }
            SetClipColor { clip, color } => {
                tl.set_clip_color(*clip, color.clone())?;
                Outcome::None
            }
            SetMediaColor { media, color } => {
                tl.set_media_color(*media, color.clone())?;
                Outcome::None
            }
            AddAdjustmentLayer { track, index, start, duration, color } => {
                Outcome::Clip { clip: tl.add_adjustment_layer(*track, *index, *start, *duration, color.clone())? }
            }
            SetMediaProxy { media, proxy } => {
                tl.set_media_proxy(*media, proxy.clone())?;
                Outcome::None
            }
            SetProjectSettings { change } => {
                tl.apply_settings(*change)?;
                Outcome::None
            }
            Batch { commands } => {
                let mut scratch = tl.clone();
                let mut outcomes = Vec::with_capacity(commands.len());
                for c in commands {
                    outcomes.push(c.apply_to(&mut scratch)?);
                }
                *tl = scratch;
                Outcome::Batch { outcomes }
            }
        })
    }

    /// Whether this command changes the document (all do, currently).
    pub fn is_mutating(&self) -> bool {
        true
    }
}

/// A timeline plus undo/redo history and a revision counter that increments
/// on every change (UIs can compare it to know when to re-render/re-cache).
#[derive(Clone, Debug, Default)]
pub struct Editor {
    timeline: Timeline,
    undo: Vec<Timeline>,
    redo: Vec<Timeline>,
    revision: u64,
}

const MAX_UNDO: usize = 200;

impl Editor {
    pub fn new(mut timeline: Timeline) -> Self {
        timeline.ensure_fresh_ids();
        Self { timeline, ..Default::default() }
    }

    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Applies a command as one undoable step.
    pub fn apply(&mut self, cmd: &Command) -> EditResult<Outcome> {
        let before = self.timeline.clone();
        let out = cmd.apply_to(&mut self.timeline)?;
        debug_assert!(self.timeline.validate().is_ok(), "invariant broken by {cmd:?}");
        if self.timeline != before {
            self.undo.push(before);
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
            self.redo.clear();
            self.revision += 1;
        }
        Ok(out)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            Some(prev) => {
                self.redo.push(std::mem::replace(&mut self.timeline, prev));
                self.revision += 1;
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.redo.pop() {
            Some(next) => {
                self.undo.push(std::mem::replace(&mut self.timeline, next));
                self.revision += 1;
                true
            }
            None => false,
        }
    }

    /// Replaces the whole document (e.g. after loading a file); clears
    /// history.
    pub fn replace(&mut self, mut timeline: Timeline) -> EditResult<()> {
        timeline.validate()?;
        timeline.ensure_fresh_ids();
        self.timeline = timeline;
        self.undo.clear();
        self.redo.clear();
        self.revision += 1;
        Ok(())
    }

    /// Serializes the document as pretty JSON (the `.vproj` format).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.timeline).expect("timeline serializes")
    }

    pub fn from_json(json: &str) -> Result<Self, EditError> {
        let tl: Timeline = serde_json::from_str(json).map_err(|e| EditError::Invalid(e.to_string()))?;
        tl.validate()?;
        Ok(Self::new(tl))
    }
}
