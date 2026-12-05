//! Proxy media: the "Generate Proxies" dialog, the background job that
//! encodes them, and the resolver that picks proxy-or-original per frame.
//!
//! * **Resolution.** `ProxyResolver::picture_path` returns the proxy file if
//!   the media has one *and it exists on disk*, otherwise the original. The
//!   existence check is cached for one second, so deleting a proxy file
//!   makes playback fall back to the original within a second, with no other
//!   action needed. Audio always plays from the original.
//! * **Job.** Encoding runs on a plain thread (one file at a time, ffmpeg
//!   itself is multi-threaded). Each finished file is attached with
//!   `Command::SetMediaProxy`, so the document records it and it can be used
//!   immediately. Proxies that already exist at the target size are reused.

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

#[derive(Default)]
pub struct ProxyResolver {
    exists: RefCell<HashMap<PathBuf, (bool, Instant)>>,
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

    /// The usable proxy of `m`, if any.
    pub fn active<'a>(&self, m: &'a Media) -> Option<&'a Proxy> {
        m.proxy.as_ref().filter(|p| self.exists(&p.path))
    }

    /// File to decode for pictures (preview, thumbnails).
    pub fn picture_path(&self, m: &Media) -> PathBuf {
        self.active(m).map(|p| p.path.clone()).unwrap_or_else(|| m.info.path.clone())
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

enum Msg {
    Started { index: usize, name: String },
    Progress(f64),
    Done { media: MediaId, proxy: Proxy, reused: bool },
    Failed { name: String, error: String },
    Finished { cancelled: bool },
}

impl AppState {
    fn proxy_targets(&self, size: ProxySize, only: Option<&[MediaId]>) -> Vec<Target> {
        self.timeline()
            .media
            .iter()
            .filter(|m| m.info.kind == MediaKind::Video)
            .filter(|m| only.is_none_or(|ids| ids.contains(&m.id)))
            .filter_map(|m| {
                let (w, h) = size.dimensions(m.info.width, m.info.height)?;
                Some(Target {
                    media: m.id,
                    name: m.name.clone(),
                    src: m.info.path.clone(),
                    dst: media::proxy_path(&m.info.path, w, h),
                    width: w,
                    height: h,
                    alpha: m.info.has_alpha,
                    duration: m.info.duration_seconds.unwrap_or(0.0),
                })
            })
            .collect()
    }

    /// Starts encoding proxies in the background. Returns how many files
    /// will be processed.
    pub fn start_proxy_job(
        &mut self,
        size: ProxySize,
        only: Option<Vec<MediaId>>,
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
        let targets = self.proxy_targets(size, only.as_deref());
        if targets.is_empty() {
            return Err("there are no videos in the project".into());
        }
        let total = targets.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = async_channel::unbounded::<Msg>();

        let thread_cancel = cancel.clone();
        std::thread::Builder::new()
            .name("proxy-job".into())
            .spawn(move || run_job(targets, thread_cancel, tx))
            .map_err(|e| format!("cannot start proxy job: {e}"))?;

        let task = cx.spawn(async move |this, cx| {
            let (mut ok, mut reused, mut failed) = (0usize, 0usize, Vec::new());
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
                        Msg::Done { media, proxy, reused: r } => {
                            if r { reused += 1 } else { ok += 1 }
                            if let Some(j) = &mut s.proxy_job {
                                j.status.done += 1;
                            }
                            s.proxies.invalidate();
                            let current = s.timeline().media(media).ok().and_then(|m| m.proxy.clone());
                            if s.timeline().media(media).is_ok() && current.as_ref() != Some(&proxy) {
                                let _ = s.apply(Command::SetMediaProxy { media, proxy: Some(proxy) }, cx);
                            }
                        }
                        Msg::Failed { name, error } => {
                            failed.push(name.clone());
                            s.error(format!("Proxy for {name} failed: {error}"), cx);
                        }
                        Msg::Finished { cancelled } => {
                            s.proxy_job = None;
                            s.proxies.invalidate();
                            let mut text = if cancelled {
                                format!("Proxy generation cancelled ({ok} created)")
                            } else {
                                format!("Proxies ready: {ok} created")
                            };
                            if reused > 0 {
                                text += &format!(", {reused} reused");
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
            status: ProxyJobStatus { done: 0, total, current: None, progress: 0.0 },
            cancel,
            _task: task,
        });
        self.info(format!("Generating {total} prox{}…", if total == 1 { "y" } else { "ies" }), cx);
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
        if t.dst.is_file() {
            let _ = tx.send_blocking(Msg::Done { media: t.media, proxy, reused: true });
            continue;
        }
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
                let _ = tx.send_blocking(Msg::Done { media: t.media, proxy, reused: false });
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
        self.proxy_dialog = Some(ProxyDraft { choice: ProxyChoice::Scale(0.5), custom: "540".into(), fresh: true, error: None });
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
        let result = d.size().and_then(|size| self.start_proxy_job(size, None, cx));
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
    let rows: Vec<AnyElement> = videos
        .iter()
        .take(6)
        .map(|m| {
            let dims = size.as_ref().ok().and_then(|s| s.dimensions(m.info.width, m.info.height));
            let exists = dims.is_some_and(|(w, h)| media::proxy_path(&m.info.path, w, h).is_file());
            let target = match dims {
                Some((w, h)) => format!("{}×{} → {w}×{h}", m.info.width, m.info.height),
                None => "—".into(),
            };
            div()
                .flex()
                .gap_2()
                .text_xs()
                .child(div().flex_1().overflow_hidden().text_ellipsis().whitespace_nowrap().child(m.name.clone()))
                .child(div().font_family("Menlo").text_color(c(theme::TEXT_DIM)).child(target))
                .when(exists, |el| el.child(div().text_color(c(0x9fd3a8)).child("exists, reused")))
                .into_any_element()
        })
        .collect();
    let more = videos.len().saturating_sub(6);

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

/// Status-bar element for a running job: "Proxies 2/10 · C0008.MP4 42%  [Cancel]".
pub fn render_job_status(state: &AppState, cx: &mut Context<AppState>) -> Option<AnyElement> {
    let j = state.proxy_job.as_ref()?;
    let s = &j.status;
    let label = match &s.current {
        Some(name) => format!("Proxies {}/{} · {name} {:.0}%", (s.done + 1).min(s.total), s.total, s.progress * 100.0),
        None => format!("Proxies {}/{}", s.done, s.total),
    };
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
