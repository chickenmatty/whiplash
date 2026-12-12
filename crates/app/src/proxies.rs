//! Proxy media: the "Generate Proxies" dialog, the background job that
//! encodes them, and the resolver that picks proxy-or-original per frame.
//!
//! * **Resolution.** `ProxyResolver::picture_path` returns the proxy file if
//!   the media has one *and it exists on disk*, otherwise the original. The
//!   existence check is cached for one second, so deleting a proxy file
//!   makes playback fall back to the original within a second, with no other
//!   action needed. Audio always plays from the original. When the project's
//!   `use_proxies` is off (File ▸ Toggle Proxies, the toolbar's Proxies
//!   button, `SetUseProxies`), pictures come from the originals while the
//!   proxies stay attached and on disk.
//!   `AppState::after_document_change` keeps `ProxyResolver::enabled` in
//!   step with the document.
//! * **Job.** Encoding runs on a plain thread (one file at a time, ffmpeg
//!   itself is multi-threaded). Each finished file is attached with
//!   `Command::SetMediaProxy`, so the document records it and it can be used
//!   immediately.
//! * **Skipping.** By default a video that already has a working proxy (any
//!   size) is skipped, and a proxy file already on disk at the target size
//!   is attached without encoding. `force` re-encodes everything selected.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::*;
use timeline::protocol::ProxyJobStatus;
use timeline::{Command, Media, MediaId, MediaKind, Proxy, ProxySize};

use crate::settings_view::{button, chip, section};
use crate::state::AppState;
use crate::theme::{self, c, with_alpha};

// ----------------------------------------------------------------------
// Resolver
// ----------------------------------------------------------------------

const EXISTS_TTL: Duration = Duration::from_secs(1);

pub struct ProxyResolver {
    exists: RefCell<HashMap<PathBuf, (bool, Instant)>>,
    /// Mirror of `Timeline::use_proxies`.
    pub enabled: bool,
}

impl Default for ProxyResolver {
    fn default() -> Self {
        Self { exists: Default::default(), enabled: true }
    }
}

impl ProxyResolver {
    fn exists(&self, path: &Path) -> bool {
        let mut cache = self.exists.borrow_mut();
        if let Some((e, at)) = cache.get(path) {
            if at.elapsed() < EXISTS_TTL {
                return *e;
            }
        }
        let e = path.is_file();
        cache.insert(path.to_path_buf(), (e, Instant::now()));
        e
    }

    /// The working proxy of `m` (attached and on disk), if any, whether or
    /// not proxies are in use.
    pub fn active<'a>(&self, m: &'a Media) -> Option<&'a Proxy> {
        m.proxy.as_ref().filter(|p| self.exists(&p.path))
    }

    /// The proxy pictures of `m` are decoded from right now, if any.
    pub fn in_use<'a>(&self, m: &'a Media) -> Option<&'a Proxy> {
        if self.enabled { self.active(m) } else { None }
    }

    /// File to decode for pictures (preview, thumbnails).
    pub fn picture_path(&self, m: &Media) -> PathBuf {
        self.in_use(m).map(|p| p.path.clone()).unwrap_or_else(|| m.info.path.clone())
    }

    /// Forget cached existence checks (after a job writes new files).
    pub fn invalidate(&self) {
        self.exists.borrow_mut().clear();
    }
}

// ----------------------------------------------------------------------
// Job
// ----------------------------------------------------------------------

pub struct ProxyJob {
    pub status: ProxyJobStatus,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

struct Target {
    media: MediaId,
    name: String,
    src: PathBuf,
    dst: PathBuf,
    width: u32,
    height: u32,
    alpha: bool,
    duration: f64,
}

/// What a "generate" request will do, computed up front.
pub struct ProxyPlan {
    /// Videos to encode.
    encode: Vec<Target>,
    /// Proxy files already on disk at the target size: attached, not encoded.
    attach: Vec<(MediaId, Proxy)>,
    /// Videos that already have a working proxy and are left alone.
    pub skipped: usize,
}

impl ProxyPlan {
    pub fn to_encode(&self) -> usize {
        self.encode.len()
    }
    pub fn to_attach(&self) -> usize {
        self.attach.len()
    }
}

/// Per-video state shown in the dialog.
#[derive(Clone, Debug, PartialEq)]
enum PlanRow {
    /// Already plays from a proxy of this size; skipped.
    HasProxy(u32, u32),
    /// The file exists on disk; it will be attached without encoding.
    OnDisk,
    /// Will be encoded (or re-encoded with `force`).
    Encode { recreate: bool },
}

enum Msg {
    Started { index: usize, name: String },
    Progress(f64),
    Done { media: MediaId, proxy: Proxy },
    Failed { name: String, error: String },
    Finished { cancelled: bool },
}

impl AppState {
    fn plan_row(&self, m: &Media, size: ProxySize, force: bool) -> Option<PlanRow> {
        let (w, h) = size.dimensions(m.info.width, m.info.height)?;
        let existing = self.proxies.active(m);
        Some(if force {
            PlanRow::Encode { recreate: existing.is_some() || media::proxy_path(&m.info.path, w, h).is_file() }
        } else if let Some(p) = existing {
            PlanRow::HasProxy(p.width, p.height)
        } else if media::proxy_path(&m.info.path, w, h).is_file() {
            PlanRow::OnDisk
        } else {
            PlanRow::Encode { recreate: false }
        })
    }

    pub fn proxy_plan(&self, size: ProxySize, only: Option<&[MediaId]>, force: bool) -> ProxyPlan {
        let mut plan = ProxyPlan { encode: Vec::new(), attach: Vec::new(), skipped: 0 };
        let videos = self
            .timeline()
            .media
            .iter()
            .filter(|m| m.info.kind == MediaKind::Video)
            .filter(|m| only.is_none_or(|ids| ids.contains(&m.id)));
        for m in videos {
            let Some((w, h)) = size.dimensions(m.info.width, m.info.height) else { continue };
            let dst = media::proxy_path(&m.info.path, w, h);
            match self.plan_row(m, size, force) {
                None => {}
                Some(PlanRow::HasProxy(..)) => plan.skipped += 1,
                Some(PlanRow::OnDisk) => plan.attach.push((m.id, Proxy { path: dst, width: w, height: h })),
                Some(PlanRow::Encode { .. }) => plan.encode.push(Target {
                    media: m.id,
                    name: m.name.clone(),
                    src: m.info.path.clone(),
                    dst,
                    width: w,
                    height: h,
                    alpha: m.info.has_alpha,
                    duration: m.info.duration_seconds.unwrap_or(0.0),
                }),
            }
        }
        plan
    }

    /// Generates proxies for the project's videos (or `only` these). Videos
    /// that already have a proxy are skipped unless `force`; proxy files
    /// already on disk are attached right away. The rest is encoded in the
    /// background. Returns how many files will be encoded.
    pub fn start_proxy_job(
        &mut self,
        size: ProxySize,
        only: Option<Vec<MediaId>>,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        if self.proxy_job.is_some() {
            return Err("proxies are already being generated".into());
        }
        if let Some(ids) = &only {
            for id in ids {
                let m = self.timeline().media(*id).map_err(|e| e.to_string())?;
                if m.info.kind != MediaKind::Video {
                    return Err(format!("media {id} ({}) is not a video", m.name));
                }
            }
        }
        if size.dimensions(1920, 1080).is_none() {
            return Err("invalid proxy size".into());
        }
        self.proxies.invalidate();
        let plan = self.proxy_plan(size, only.as_deref(), force);
        let videos = plan.encode.len() + plan.attach.len() + plan.skipped;
        if videos == 0 {
            return Err("there are no videos in the project".into());
        }
        let attached = plan.attach.len();
        for (media, proxy) in plan.attach {
            let _ = self.apply(Command::SetMediaProxy { media, proxy: Some(proxy) }, cx);
        }
        let skipped = plan.skipped;
        let targets = plan.encode;
        let total = targets.len();
        if total == 0 {
            let mut text = format!("All {videos} video{} already have proxies", if videos == 1 { "" } else { "s" });
            if attached > 0 {
                text += &format!(" ({attached} attached from disk)");
            }
            self.info(text + ". Use \"Recreate existing\" to encode them again.", cx);
            cx.notify();
            return Ok(0);
        }
        let skipped = skipped + attached;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = async_channel::unbounded::<Msg>();

        let thread_cancel = cancel.clone();
        std::thread::Builder::new()
            .name("proxy-job".into())
            .spawn(move || run_job(targets, thread_cancel, tx))
            .map_err(|e| format!("cannot start proxy job: {e}"))?;

        let task = cx.spawn(async move |this, cx| {
            let mut failed = Vec::new();
            while let Ok(msg) = rx.recv().await {
                let finished = matches!(msg, Msg::Finished { .. });
                let alive = this.update(cx, |s, cx| {
                    match msg {
                        Msg::Started { index, name } => {
                            if let Some(j) = &mut s.proxy_job {
                                j.status.done = index;
                                j.status.current = Some(name);
                                j.status.progress = 0.0;
                            }
                        }
                        Msg::Progress(p) => {
                            if let Some(j) = &mut s.proxy_job {
                                j.status.progress = p;
                            }
                        }
                        Msg::Done { media, proxy } => {
                            if let Some(j) = &mut s.proxy_job {
                                j.status.done += 1;
                                j.status.created += 1;
                            }
                            s.proxies.invalidate();
                            let current = s.timeline().media(media).ok().and_then(|m| m.proxy.clone());
                            if s.timeline().media(media).is_ok() && current.as_ref() != Some(&proxy) {
                                let _ = s.apply(Command::SetMediaProxy { media, proxy: Some(proxy) }, cx);
                            }
                        }
                        Msg::Failed { name, error } => {
                            if let Some(j) = &mut s.proxy_job {
                                j.status.done += 1;
                            }
                            failed.push(name.clone());
                            s.error(format!("Proxy for {name} failed: {error}"), cx);
                        }
                        Msg::Finished { cancelled } => {
                            let status = s.proxy_job.take().map(|j| j.status).unwrap_or_default();
                            s.proxies.invalidate();
                            let created = status.created;
                            let mut text = if cancelled {
                                format!("Proxy generation cancelled ({created} of {} created)", status.total)
                            } else {
                                format!("Proxies ready: {created} created")
                            };
                            if status.skipped > 0 {
                                text += &format!(", {} skipped (already had one)", status.skipped);
                            }
                            if failed.is_empty() {
                                s.info(text, cx);
                            } else {
                                s.error(format!("{text}, {} failed ({})", failed.len(), failed.join(", ")), cx);
                            }
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() || finished {
                    break;
                }
            }
        });

        self.proxy_job = Some(ProxyJob {
            status: ProxyJobStatus { done: 0, total, created: 0, skipped, current: None, progress: 0.0 },
            cancel,
            _task: task,
        });
        let mut text = format!("Generating {total} prox{}", if total == 1 { "y" } else { "ies" });
        if skipped > 0 {
            text += &format!(" ({skipped} already had one)");
        }
        self.info(text + "…", cx);
        cx.notify();
        Ok(total)
    }

    pub fn cancel_proxy_job(&mut self, cx: &mut Context<Self>) -> bool {
        match &self.proxy_job {
            Some(j) => {
                j.cancel.store(true, Ordering::Relaxed);
                self.info("Cancelling proxy generation…", cx);
                true
            }
            None => false,
        }
    }
}

fn run_job(targets: Vec<Target>, cancel: Arc<AtomicBool>, tx: async_channel::Sender<Msg>) {
    for (index, t) in targets.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let proxy = Proxy { path: t.dst.clone(), width: t.width, height: t.height };
        let _ = tx.send_blocking(Msg::Started { index, name: t.name.clone() });
        let mut last = -1.0;
        let result = media::generate_proxy(&t.src, &t.dst, t.width, t.height, t.alpha, t.duration, &cancel, |p| {
            if p - last >= 0.01 || p >= 1.0 {
                last = p;
                let _ = tx.try_send(Msg::Progress(p));
            }
        });
        match result {
            Ok(()) => {
                let _ = tx.send_blocking(Msg::Done { media: t.media, proxy });
            }
            Err(_) if cancel.load(Ordering::Relaxed) => break,
            Err(e) => {
                let _ = tx.send_blocking(Msg::Failed { name: t.name, error: e.to_string() });
            }
        }
    }
    let _ = tx.send_blocking(Msg::Finished { cancelled: cancel.load(Ordering::Relaxed) });
}

// ----------------------------------------------------------------------
// Dialog
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProxyChoice {
    Scale(f64),
    Custom,
}

const SCALES: [(&str, f64); 3] = [("3/4", 0.75), ("1/2", 0.5), ("1/4", 0.25)];

#[derive(Clone, Debug)]
pub struct ProxyDraft {
    pub choice: ProxyChoice,
    /// Custom target height in pixels (width follows each video's aspect).
    pub custom: String,
    /// The next typed digit replaces `custom` (set when Custom is picked).
    pub fresh: bool,
    /// Re-encode videos that already have a proxy.
    pub force: bool,
    pub error: Option<String>,
}

impl ProxyDraft {
    fn size(&self) -> Result<ProxySize, String> {
        match self.choice {
            ProxyChoice::Scale(s) => Ok(ProxySize::Scale(s)),
            ProxyChoice::Custom => match self.custom.parse::<u32>() {
                Ok(h) if (16..=8192).contains(&h) => Ok(ProxySize::Height(h)),
                _ => Err("Enter a height between 16 and 8192 pixels".into()),
            },
        }
    }
}

impl AppState {
    pub fn open_proxy_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.proxy_job.is_some() {
            self.info("Proxies are already being generated (Cancel in the status bar)", cx);
            return;
        }
        self.close_context_menu(cx);
        self.cancel_drag(cx);
        self.proxy_dialog = Some(ProxyDraft { choice: ProxyChoice::Scale(0.5), custom: "540".into(), fresh: true, force: false, error: None });
        window.focus(&self.proxy_focus);
        cx.notify();
    }

    pub fn close_proxy_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.proxy_dialog.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn confirm_proxy_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.proxy_dialog.clone() else { return };
        let result = d.size().and_then(|size| {
            let plan = self.proxy_plan(size, None, d.force);
            if plan.to_encode() == 0 && plan.to_attach() == 0 && plan.skipped > 0 {
                return Err("Every video already has a proxy. Turn on \"Recreate existing\" to encode them again.".into());
            }
            self.start_proxy_job(size, None, d.force, cx)
        });
        match result {
            Ok(_) => self.close_proxy_dialog(window, cx),
            Err(e) => {
                if let Some(d) = &mut self.proxy_dialog {
                    d.error = Some(e);
                }
                cx.notify();
            }
        }
    }

    fn update_proxy_draft(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ProxyDraft)) {
        if let Some(d) = &mut self.proxy_dialog {
            f(d);
            d.error = None;
            cx.notify();
        }
    }

    fn on_proxy_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.platform || ks.modifiers.control {
            return;
        }
        cx.stop_propagation();
        let key = ks.key.clone();
        match key.as_str() {
            "escape" => self.close_proxy_dialog(window, cx),
            "enter" => self.confirm_proxy_dialog(window, cx),
            _ => self.update_proxy_draft(cx, |d| {
                if key == "backspace" {
                    d.choice = ProxyChoice::Custom;
                    d.fresh = false;
                    d.custom.pop();
                } else if key.len() == 1 && key.chars().all(|c| c.is_ascii_digit()) {
                    if d.choice != ProxyChoice::Custom || d.fresh {
                        d.custom.clear();
                    }
                    d.choice = ProxyChoice::Custom;
                    d.fresh = false;
                    if d.custom.len() < 4 {
                        d.custom.push_str(&key);
                    }
                }
            }),
        }
    }
}

pub fn render_proxy_dialog(state: &AppState, cx: &mut Context<AppState>) -> Option<AnyElement> {
    let d = state.proxy_dialog.as_ref()?;
    let videos: Vec<&Media> = state.timeline().media.iter().filter(|m| m.info.kind == MediaKind::Video).collect();
    let size = d.size();

    // Size chips.
    let mut chips: Vec<AnyElement> = SCALES
        .iter()
        .enumerate()
        .map(|(i, (label, s))| {
            let s = *s;
            chip(("pscale", i), *label, d.choice == ProxyChoice::Scale(s))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.update_proxy_draft(cx, |d| d.choice = ProxyChoice::Scale(s))
                    }),
                )
                .into_any_element()
        })
        .collect();
    let custom_active = d.choice == ProxyChoice::Custom;
    chips.push(
        chip("pscale-custom", "Custom", custom_active)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.update_proxy_draft(cx, |d| {
                        d.choice = ProxyChoice::Custom;
                        d.fresh = true;
                    })
                }),
            )
            .into_any_element(),
    );

    let custom_field = div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().text_sm().text_color(c(theme::TEXT_DIM)).child("Height"))
        .child(
            div()
                .id("proxy-height")
                .w(px(80.0))
                .h(px(30.0))
                .px_2()
                .flex()
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(if custom_active { c(theme::ACCENT) } else { c(theme::BORDER) })
                .bg(c(theme::BG))
                .font_family("Menlo")
                .text_sm()
                .cursor_text()
                .child(d.custom.clone())
                .when(custom_active, |el| el.child(div().w(px(1.5)).h(px(16.0)).ml(px(1.0)).bg(c(theme::ACCENT))))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.proxy_focus);
                        this.update_proxy_draft(cx, |d| {
                            d.choice = ProxyChoice::Custom;
                            d.fresh = true;
                        });
                    }),
                ),
        )
        .child(div().text_xs().text_color(c(theme::TEXT_DIM)).child("px (width keeps each video's aspect ratio)"));

    // Per-file preview of the resulting sizes.
    let plan_rows: Vec<Option<PlanRow>> = videos
        .iter()
        .map(|m| size.as_ref().ok().and_then(|s| state.plan_row(m, *s, d.force)))
        .collect();
    let with_proxy = videos.iter().filter(|m| state.proxies.active(m).is_some()).count();
    let to_encode = plan_rows.iter().filter(|r| matches!(r, Some(PlanRow::Encode { .. }))).count();
    let rows: Vec<AnyElement> = videos
        .iter()
        .zip(&plan_rows)
        .take(8)
        .map(|(m, row)| {
            let dims = size.as_ref().ok().and_then(|s| s.dimensions(m.info.width, m.info.height));
            let target = match dims {
                Some((w, h)) => format!("{}×{} → {w}×{h}", m.info.width, m.info.height),
                None => "—".into(),
            };
            let (note, color) = match row {
                Some(PlanRow::HasProxy(w, h)) => (format!("skip · has {w}×{h}"), 0x9fd3a8),
                Some(PlanRow::OnDisk) => ("on disk · attach".to_string(), 0x9fd3a8),
                Some(PlanRow::Encode { recreate: true }) => ("recreate".to_string(), theme::PROXY_BADGE),
                Some(PlanRow::Encode { recreate: false }) => ("generate".to_string(), theme::TEXT),
                None => (String::new(), theme::TEXT_DIM),
            };
            div()
                .flex()
                .gap_2()
                .text_xs()
                .child(div().flex_1().overflow_hidden().text_ellipsis().whitespace_nowrap().child(m.name.clone()))
                .child(div().flex_none().font_family("Menlo").text_color(c(theme::TEXT_DIM)).child(target))
                .child(div().flex_none().w(px(120.0)).flex().justify_end().whitespace_nowrap().text_color(c(color)).child(note))
                .into_any_element()
        })
        .collect();
    let more = videos.len().saturating_sub(8);
    let force = d.force;
    let summary = format!(
        "{with_proxy} of {} video{} already {} a proxy · {to_encode} to generate",
        videos.len(),
        if videos.len() == 1 { "" } else { "s" },
        if with_proxy == 1 { "has" } else { "have" },
    );

    let folder = videos
        .first()
        .map(|m| m.info.path.parent().unwrap_or(Path::new("")).join(media::PROXY_DIR).display().to_string())
        .unwrap_or_default();
    let error = d.error.clone().or_else(|| if videos.is_empty() { Some("There are no videos in this project.".into()) } else { None });

    let panel = div()
        .id("proxy-panel")
        .w(px(520.0))
        .max_h_full()
        .overflow_y_scroll()
        .p_5()
        .flex()
        .flex_col()
        .gap_5()
        .bg(c(theme::PANEL))
        .border_1()
        .border_color(c(theme::BORDER))
        .rounded_lg()
        .shadow_lg()
        .text_color(c(theme::TEXT))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_lg().child("Generate Proxies"))
                .child(div().text_sm().text_color(c(theme::TEXT_DIM)).child(format!(
                    "Smaller ProRes Proxy copies of the {} video{} in this project, for smooth playback. \
                     Audio and export keep using the originals. Delete a proxy file to go back to the original.",
                    videos.len(),
                    if videos.len() == 1 { "" } else { "s" }
                ))),
        )
        .child(section("Proxy size").child(div().flex().flex_wrap().gap_1p5().children(chips)).when(custom_active, |s| s.child(custom_field)))
        .when(!videos.is_empty(), |p| {
            p.child(
                section("Files")
                    .child(div().text_sm().child(summary))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(chip("proxy-force", if force { "✓ Recreate existing" } else { "Recreate existing" }, force).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| this.update_proxy_draft(cx, |d| d.force = !d.force)),
                            ))
                            .child(div().text_xs().text_color(c(theme::TEXT_DIM)).child(if force {
                                "Every video is encoded again, replacing its proxy."
                            } else {
                                "Videos that already have a proxy are skipped."
                            })),
                    )
                    .children(rows)
                    .when(more > 0, |s| s.child(div().text_xs().text_color(c(theme::TEXT_DIM)).child(format!("…and {more} more"))))
                    .child(div().text_xs().text_color(c(theme::TEXT_DIM)).child(format!("Saved in {folder}"))),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().text_sm().text_color(c(theme::ERROR)).children(error))
                .child(button("proxy-cancel", "Cancel", false).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.close_proxy_dialog(window, cx)
                    }),
                ))
                .child(button("proxy-generate", "Generate", true).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.confirm_proxy_dialog(window, cx)
                    }),
                )),
        );

    Some(
        div()
            .id("proxy-overlay")
            .key_context("ProxyDialog")
            .track_focus(&state.proxy_focus)
            .on_key_down(cx.listener(AppState::on_proxy_key))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(with_alpha(c(0x000000), 0.55))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.close_proxy_dialog(window, cx)),
            )
            .child(panel)
            .into_any_element(),
    )
}

/// Status-bar element for a running job:
/// "Proxies 3/10 · C0008.MP4 42% · 2 created, 4 skipped  [Cancel]".
pub fn render_job_status(state: &AppState, cx: &mut Context<AppState>) -> Option<AnyElement> {
    let j = state.proxy_job.as_ref()?;
    let s = &j.status;
    let mut label = match &s.current {
        Some(name) => format!("Proxies {}/{} · {name} {:.0}%", (s.done + 1).min(s.total), s.total, s.progress * 100.0),
        None => format!("Proxies {}/{}", s.done, s.total),
    };
    label += &format!(" · {} created", s.created);
    if s.skipped > 0 {
        label += &format!(", {} skipped", s.skipped);
    }
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_color(c(0xffcf6b)).child(label))
            .child(chip("proxy-job-cancel", "Cancel", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.cancel_proxy_job(cx);
                }),
            ))
            .into_any_element(),
    )
}
