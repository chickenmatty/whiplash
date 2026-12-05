//! `video-editor`: GPUI desktop video editor.
//!
//! Usage: `video-editor [media files...]` imports files at startup;
//! `video-editor project.vproj` opens a project.
//!
//! Modules:
//! * `state`         — `AppState` entity: editor, session, playback, import/save
//! * `timeline_view` — ruler, track headers, clip lanes, drag/trim/snap, gaps
//! * `ruler`         — adaptive tick step selection and labels
//! * `preview`       — layered composite of all visible tracks at the playhead
//! * `context_menu`  — right-click overlay menus
//! * `settings_view` — Project Settings sheet (size, frame rate, encoding)
//! * `proxies`       — proxy generation dialog/job and proxy-or-original resolution
//! * `export`        — File ▸ Export…: background render of the timeline to a video file
//! * `control`       — Unix-socket JSON control server
//! * `images`        — `RenderImage` cache with GPU atlas eviction
//! * `theme`         — colors and layout constants

mod context_menu;
mod control;
mod export;
mod images;
mod preview;
mod proxies;
mod ruler;
mod settings_view;
mod state;
mod theme;
mod timeline_view;

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::*;
use timeline::protocol::socket_path;

use crate::state::AppState;
use crate::theme::{c, with_alpha};

actions!(
    video_editor,
    [
        Quit,
        Import,
        OpenProject,
        SaveProject,
        SaveProjectAs,
        Undo,
        Redo,
        DeleteSelection,
        Split,
        ZoomIn,
        ZoomOut,
        ZoomToFit,
        AddTrack,
        PlayPause,
        StepBack,
        StepForward,
        StepBackSecond,
        StepForwardSecond,
        GoToStart,
        GoToEnd,
        Escape,
        ToggleCheckerboard,
        SelectAll,
        OpenProjectSettings,
        GenerateProxies,
        CancelProxyGeneration,
        Export,
        CancelExport,
    ]
);

/// Editor shortcuts are disabled while the Project Settings sheet has focus
/// (it needs digits, Backspace, Escape, … for its own fields).
const EDITOR_CONTEXT: &str = "!ProjectSettings && !ProxyDialog";

fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-i", Import, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-o", OpenProject, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-s", SaveProject, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-shift-s", SaveProjectAs, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-e", Export, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-z", Undo, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-shift-z", Redo, Some(EDITOR_CONTEXT)),
        KeyBinding::new("delete", DeleteSelection, Some(EDITOR_CONTEXT)),
        KeyBinding::new("backspace", DeleteSelection, Some(EDITOR_CONTEXT)),
        KeyBinding::new("s", Split, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-k", Split, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-=", ZoomIn, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-+", ZoomIn, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd--", ZoomOut, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-0", ZoomToFit, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-t", AddTrack, Some(EDITOR_CONTEXT)),
        KeyBinding::new("space", PlayPause, Some(EDITOR_CONTEXT)),
        KeyBinding::new("left", StepBack, Some(EDITOR_CONTEXT)),
        KeyBinding::new("right", StepForward, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-left", StepBackSecond, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-right", StepForwardSecond, Some(EDITOR_CONTEXT)),
        KeyBinding::new("home", GoToStart, Some(EDITOR_CONTEXT)),
        KeyBinding::new("end", GoToEnd, Some(EDITOR_CONTEXT)),
        KeyBinding::new("escape", Escape, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-a", SelectAll, Some(EDITOR_CONTEXT)),
        KeyBinding::new("cmd-,", OpenProjectSettings, None),
    ]
}

fn menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "Video Editor".into(),
            items: vec![
                MenuItem::action("Project Settings…", OpenProjectSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Video Editor", Quit),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("Import…", Import),
                MenuItem::separator(),
                MenuItem::action("Open Project…", OpenProject),
                MenuItem::action("Save Project", SaveProject),
                MenuItem::action("Save Project As…", SaveProjectAs),
                MenuItem::separator(),
                MenuItem::action("Export…", Export),
                MenuItem::action("Cancel Export", CancelExport),
                MenuItem::separator(),
                MenuItem::action("Generate Proxies…", GenerateProxies),
                MenuItem::action("Cancel Proxy Generation", CancelProxyGeneration),
                MenuItem::separator(),
                MenuItem::action("Project Settings…", OpenProjectSettings),
            ],
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Undo", Undo),
                MenuItem::action("Redo", Redo),
                MenuItem::separator(),
                MenuItem::action("Split at Playhead", Split),
                MenuItem::action("Delete Selected Clips", DeleteSelection),
                MenuItem::action("Select All Clips", SelectAll),
            ],
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                MenuItem::action("Zoom to Fit", ZoomToFit),
                MenuItem::separator(),
                MenuItem::action("Toggle Checkerboard", ToggleCheckerboard),
            ],
        },
        Menu {
            name: "Timeline".into(),
            items: vec![
                MenuItem::action("Play / Pause", PlayPause),
                MenuItem::action("Go to Start", GoToStart),
                MenuItem::action("Go to End", GoToEnd),
                MenuItem::separator(),
                MenuItem::action("New Track", AddTrack),
            ],
        },
    ]
}

impl AppState {
    fn prompt_import(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |s, cx| s.import_paths(paths, cx)).ok();
            }
        })
        .detach();
    }

    fn prompt_open(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Project".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    this.update(cx, |s, cx| {
                        let _ = s.load_project(&p, cx);
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    fn prompt_save(&mut self, force_dialog: bool, cx: &mut Context<Self>) {
        if !force_dialog {
            if let Some(p) = self.project_path.clone() {
                let _ = self.save_project(&p, cx);
                return;
            }
        }
        let dir = self
            .project_path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let rx = cx.prompt_for_new_path(&dir, Some("project.vproj"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut path))) = rx.await {
                if path.extension().is_none() {
                    path.set_extension("vproj");
                }
                this.update(cx, |s, cx| {
                    let _ = s.save_project(&path, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tl = self.timeline();
        let fr = tl.frame_rate;
        let fps = fr.as_f64();
        let ppf = self.pps / fps;
        let fps_label = if fr.den == 1 {
            format!("{} fps", fr.num)
        } else {
            format!("{fps:.3} fps")
        };
        let zoom_label = if ppf >= 1.0 {
            format!("{ppf:.1} px/frame")
        } else {
            format!("{:.1} px/s", self.pps)
        };
        let duration = tl.duration();
        let (msg, msg_err) = match &self.message {
            Some(m) => (m.text.clone(), m.error),
            None => (String::new(), false),
        };
        let title = self
            .project_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into());

        let button = |id: &'static str, label: String, active: bool| {
            div()
                .id(id)
                .px_2()
                .py(px(2.0))
                .rounded_sm()
                .text_sm()
                .cursor_pointer()
                .bg(if active {
                    c(theme::ACCENT)
                } else {
                    c(theme::PANEL_2)
                })
                .text_color(c(theme::TEXT))
                .hover(|s| s.bg(with_alpha(c(theme::ACCENT), 0.7)))
                .child(label)
        };

        div()
            .h(px(theme::TOOLBAR_H))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_3()
            .bg(c(theme::PANEL))
            .border_t_1()
            .border_color(c(theme::BORDER))
            .text_sm()
            .text_color(c(theme::TEXT))
            .child(
                button(
                    "play",
                    if self.playing {
                        "❚❚ Pause".into()
                    } else {
                        "▶ Play".into()
                    },
                    self.playing,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| this.toggle_play(cx)),
                ),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_base()
                    .text_color(c(0xffffff))
                    .child(fr.timecode(self.playhead)),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_color(c(theme::TEXT_DIM))
                    .child(format!("frame {}", self.playhead)),
            )
            .child(
                div()
                    .text_color(c(theme::TEXT_DIM))
                    .child(format!("/ {}", fr.timecode(duration))),
            )
            .child(
                div()
                    .id("fps-settings")
                    .text_color(c(theme::TEXT_DIM))
                    .cursor_pointer()
                    .hover(|s| s.text_color(c(theme::TEXT)))
                    .child(format!("{fps_label} · {}×{}", tl.width, tl.height))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| this.open_settings(window, cx)),
                    ),
            )
            .child(div().text_color(c(theme::TEXT_DIM)).child(zoom_label))
            .child(
                button("checker", "Alpha grid".into(), self.checkerboard).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.checkerboard = !this.checkerboard;
                        cx.notify();
                    }),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(if msg_err {
                        c(theme::ERROR)
                    } else {
                        c(0x9fd3a8)
                    })
                    .child(msg),
            )
            .children(proxies::render_job_status(self, cx))
            .children(export::render_job_status(self, cx))
            .when(self.pending_imports > 0, |d| {
                d.child(
                    div()
                        .text_color(c(theme::TEXT_DIM))
                        .child(format!("probing {}…", self.pending_imports)),
                )
            })
            .child(div().text_color(c(theme::TEXT_DIM)).child(title))
    }
}

impl Focusable for AppState {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AppState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.images.begin_frame(window, cx);
        if self.playing {
            self.tick();
            window.request_animation_frame();
        }
        let preview = self.render_preview(window, cx);
        let toolbar = self.render_toolbar(cx);
        let timeline = self.render_timeline(window, cx);
        let menu = context_menu::render_context_menu(self, window, cx);
        let settings = settings_view::render_settings(self, cx);
        let proxy_dialog = proxies::render_proxy_dialog(self, cx);

        div()
            .id("root")
            .key_context("VideoEditor")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(c(theme::BG))
            .text_color(c(theme::TEXT))
            .font_family(".SystemUIFont")
            .on_action(cx.listener(|this, _: &OpenProjectSettings, window, cx| {
                this.open_settings(window, cx)
            }))
            .on_action(cx.listener(|this, _: &GenerateProxies, window, cx| {
                this.open_proxy_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CancelProxyGeneration, _, cx| {
                if !this.cancel_proxy_job(cx) {
                    this.info("No proxy generation is running", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Export, _, cx| this.prompt_export(cx)))
            .on_action(cx.listener(|this, _: &CancelExport, _, cx| {
                if !this.cancel_export(cx) {
                    this.info("No export is running", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Import, _, cx| this.prompt_import(cx)))
            .on_action(cx.listener(|this, _: &OpenProject, _, cx| this.prompt_open(cx)))
            .on_action(cx.listener(|this, _: &SaveProject, _, cx| this.prompt_save(false, cx)))
            .on_action(cx.listener(|this, _: &SaveProjectAs, _, cx| this.prompt_save(true, cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| {
                this.undo(cx);
            }))
            .on_action(cx.listener(|this, _: &Redo, _, cx| {
                this.redo(cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteSelection, _, cx| this.delete_selected(cx)))
            .on_action(cx.listener(|this, _: &Split, _, cx| this.split_at_playhead(cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                this.zoom_by(1.5);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                this.zoom_by(1.0 / 1.5);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ZoomToFit, _, cx| {
                this.zoom_to_fit();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &AddTrack, _, cx| this.add_track(None, cx)))
            .on_action(cx.listener(|this, _: &PlayPause, _, cx| this.toggle_play(cx)))
            .on_action(cx.listener(|this, _: &StepBack, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &StepForward, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &StepBackSecond, _, cx| {
                let n = this.timeline().frame_rate.seconds_to_frame_round(1.0);
                this.step(-n, cx)
            }))
            .on_action(cx.listener(|this, _: &StepForwardSecond, _, cx| {
                let n = this.timeline().frame_rate.seconds_to_frame_round(1.0);
                this.step(n, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToStart, _, cx| {
                this.seek(0, cx);
                this.ensure_playhead_visible();
            }))
            .on_action(cx.listener(|this, _: &GoToEnd, _, cx| {
                let end = this.timeline().duration();
                this.seek(end, cx);
                this.ensure_playhead_visible();
            }))
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                this.close_context_menu(cx);
                this.cancel_drag(cx);
                if this.selected_gap.take().is_some() {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleCheckerboard, _, cx| {
                this.checkerboard = !this.checkerboard;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selected_gap = None;
                this.selected_clips = this
                    .timeline()
                    .tracks
                    .iter()
                    .flat_map(|t| t.clips.iter().map(|c| c.id))
                    .collect();
                cx.notify();
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.import_paths(paths.paths().to_vec(), cx);
            }))
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style.bg(with_alpha(c(theme::ACCENT), 0.12))
            })
            .child(preview)
            .child(toolbar)
            .child(timeline)
            .children(menu)
            .children(settings)
            .children(proxy_dialog)
    }
}

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let args: Vec<PathBuf> = args
        .into_iter()
        .map(|p| {
            if p.is_absolute() {
                p
            } else {
                std::env::current_dir().map(|d| d.join(&p)).unwrap_or(p)
            }
        })
        .collect();

    Application::new().run(move |cx: &mut App| {
        cx.bind_keys(key_bindings());
        cx.on_action(|_: &Quit, cx: &mut App| {
            media::kill_running_exports();
            cx.quit()
        });
        cx.set_menus(menus());

        let bounds = Bounds::centered(None, size(px(1360.0), px(880.0)), cx);
        let handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Video Editor".into()),
                        ..Default::default()
                    }),
                    focus: true,
                    show: true,
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| AppState::new(window, cx)),
            )
            .expect("open window");

        if !args.is_empty() {
            handle
                .update(cx, |state, _window, cx| {
                    state.import_paths(args.clone(), cx)
                })
                .ok();
        }

        cx.on_window_closed(|cx| {
            media::kill_running_exports();
            let _ = std::fs::remove_file(socket_path());
            cx.quit();
        })
        .detach();
        cx.activate(true);
    });
}
