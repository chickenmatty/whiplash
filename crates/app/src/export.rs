//! Export: renders the timeline to a video file in the background.
//!
//! * **UI.** File ▸ Export… (⌘E) opens the system save panel, named after the
//!   project with the extension of the project's codec (`.mp4`, or `.mov` for
//!   ProRes). The codec, quality and audio bitrate come from Project
//!   Settings. Progress and a Cancel button appear in the toolbar.
//! * **Snapshot.** The job renders a copy of the document taken when it
//!   starts, so editing (or loading another project) while it runs is safe.
//! * **Work.** All of it happens in `media::export` on a plain thread: one
//!   ffmpeg process, killed by Cancel. Nothing is written to the destination
//!   unless the export succeeds.
//! * **Control.** `Request::Export` / `Request::CancelExport` start and stop
//!   the same job; `SessionState` reports `export_job` and `last_export`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::*;
use gpui::*;
use timeline::protocol::{ExportJobStatus, ExportResult};

use crate::settings_view::chip;
use crate::state::AppState;
use crate::theme::{self, c};

pub struct ExportJob {
    pub status: ExportJobStatus,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

enum Msg {
    Progress(f64),
    Finished(Result<(), String>),
}

/// `path` with the extension the project's codec needs (`.mp4` / `.mov`).
///
/// A video extension that doesn't match (`out.mov` for H.264) is replaced;
/// any other suffix is part of the name (`my.clip` becomes `my.clip.mp4`).
pub fn with_codec_extension(mut path: PathBuf, codec_ext: &str) -> PathBuf {
    const VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "mov", "m4v", "mkv", "avi", "webm"];
    match path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()) {
        Some(e) if e == codec_ext => {}
        Some(e) if VIDEO_EXTENSIONS.contains(&e.as_str()) => {
            path.set_extension(codec_ext);
        }
        Some(_) => {
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".{codec_ext}"));
            path.set_file_name(name);
        }
        None => {
            path.set_extension(codec_ext);
        }
    }
    path
}

impl AppState {
    /// Starts exporting the current document to `path`. The file's container
    /// is chosen by the project's codec, so a mismatching extension is
    /// corrected by the callers that pick paths (the save panel); a path
    /// given over the socket is used as it is.
    pub fn start_export(&mut self, path: PathBuf, overwrite: bool, cx: &mut Context<Self>) -> Result<(), String> {
        if self.export_job.is_some() {
            return Err("an export is already running".into());
        }
        let tl = self.timeline().clone();
        if tl.duration() < 1 {
            return Err("the timeline is empty, there is nothing to export".into());
        }
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if !dir.is_dir() {
            return Err(format!("the folder {} does not exist", dir.display()));
        }
        if path.is_dir() {
            return Err(format!("{} is a folder", path.display()));
        }
        if path.exists() && !overwrite {
            return Err(format!("{} already exists (pass overwrite to replace it)", path.display()));
        }
        let missing: Vec<String> = tl
            .tracks
            .iter()
            .flat_map(|t| t.clips.iter())
            .filter_map(|clip| tl.media(clip.media).ok())
            .filter(|m| !m.info.path.is_file())
            .map(|m| m.name.clone())
            .collect();
        if let Some(name) = missing.first() {
            return Err(format!("the source file of {name} is missing, so the project cannot be exported"));
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let (thread_cancel, dst) = (cancel.clone(), path.clone());
        std::thread::Builder::new()
            .name("export-job".into())
            .spawn(move || {
                let mut last = -1.0;
                let result = media::export(&tl, &dst, &thread_cancel, |p| {
                    if p - last >= 0.005 || p >= 1.0 {
                        last = p;
                        let _ = tx.try_send(Msg::Progress(p));
                    }
                });
                let _ = tx.send_blocking(Msg::Finished(result.map_err(|e| format!("{e:#}"))));
            })
            .map_err(|e| format!("cannot start the export: {e}"))?;

        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let dest = path.clone();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                let finished = matches!(msg, Msg::Finished(_));
                let alive = this.update(cx, |s, cx| {
                    match msg {
                        Msg::Progress(p) => {
                            if let Some(j) = &mut s.export_job {
                                j.status.progress = p;
                            }
                        }
                        Msg::Finished(result) => {
                            s.export_job = None;
                            let (ok, error) = match result {
                                Ok(()) => (true, None),
                                Err(e) => (false, Some(e)),
                            };
                            match &error {
                                None => s.info(format!("Exported {name}"), cx),
                                Some(e) if e == "cancelled" => s.info("Export cancelled", cx),
                                Some(e) => s.error(format!("Export failed: {e}"), cx),
                            }
                            s.last_export = Some(ExportResult { path: dest.clone(), ok, error });
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() || finished {
                    break;
                }
            }
        });

        self.last_export = None;
        self.export_job = Some(ExportJob { status: ExportJobStatus { path: path.clone(), progress: 0.0 }, cancel, _task: task });
        self.info("Export started", cx);
        cx.notify();
        Ok(())
    }

    pub fn cancel_export(&mut self, cx: &mut Context<Self>) -> bool {
        match &self.export_job {
            Some(j) => {
                j.cancel.store(true, Ordering::Relaxed);
                self.info("Cancelling export…", cx);
                true
            }
            None => false,
        }
    }

    /// File ▸ Export…: asks where to save, then starts the job.
    pub fn prompt_export(&mut self, cx: &mut Context<Self>) {
        if self.export_job.is_some() {
            self.info("An export is already running (Cancel in the toolbar)", cx);
            return;
        }
        if self.timeline().duration() < 1 {
            self.error("The timeline is empty, there is nothing to export", cx);
            return;
        }
        let ext = self.timeline().encoding.video_codec.extension();
        let dir = self
            .last_export_dir
            .clone()
            .or_else(|| self.project_path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let stem = self
            .project_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into());
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("{stem}.{ext}")));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                this.update(cx, |s, cx| {
                    // Re-read the codec: it may have changed while the panel was open.
                    let ext = s.timeline().encoding.video_codec.extension();
                    let path = with_codec_extension(path, ext);
                    s.last_export_dir = path.parent().map(Path::to_path_buf);
                    // The save panel already asked before replacing a file.
                    if let Err(e) = s.start_export(path, true, cx) {
                        s.error(format!("Export failed: {e}"), cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }
}

/// Toolbar element for a running export: "Exporting out.mp4 42%  [Cancel]".
pub fn render_job_status(state: &AppState, cx: &mut Context<AppState>) -> Option<AnyElement> {
    let j = state.export_job.as_ref()?;
    let name = j.status.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let label = format!("Exporting {name} {:.0}%", j.status.progress * 100.0);
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_color(c(theme::PROXY_BADGE)).child(label))
            .child(chip("export-cancel", "Cancel", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.cancel_export(cx);
                }),
            ))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: that would bring in gpui's `test` macro and shadow `#[test]`.
    use std::path::PathBuf;

    use super::with_codec_extension;

    #[test]
    fn extension_follows_the_codec() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(with_codec_extension(p("/a/out"), "mp4"), p("/a/out.mp4"));
        assert_eq!(with_codec_extension(p("/a/out.mp4"), "mp4"), p("/a/out.mp4"));
        assert_eq!(with_codec_extension(p("/a/out.MP4"), "mp4"), p("/a/out.MP4"));
        assert_eq!(with_codec_extension(p("/a/out.mp4"), "mov"), p("/a/out.mov"));
        assert_eq!(with_codec_extension(p("/a/my.clip"), "mp4"), p("/a/my.clip.mp4"));
    }
}
