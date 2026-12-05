//! Project Settings page: canvas size, frame rate and export encoding.
//!
//! Rendered as a modal sheet over the editor. Edits happen on a draft and are
//! applied as a single `Command::SetProjectSettings` (one undo step), so the
//! UI goes through the same validated path as the control socket.
//!
//! Width/height are simple numeric fields with their own key handling. The
//! sheet's `ProjectSettings` key context disables the editor's single-key
//! shortcuts (see `key_bindings` in `main.rs`) while it is open.

use gpui::prelude::*;
use gpui::*;
use timeline::settings::{MAX_DIMENSION, MIN_DIMENSION};
use timeline::{Command, Encoding, FrameRate, Quality, SettingsChange, VideoCodec, FRAME_RATE_PRESETS};

use crate::state::AppState;
use crate::theme::{self, c, with_alpha};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Width,
    Height,
}

/// Unsaved edits shown in the settings sheet.
#[derive(Clone, Debug)]
pub struct SettingsDraft {
    pub width: String,
    pub height: String,
    pub editing: Option<Field>,
    pub frame_rate: FrameRate,
    pub encoding: Encoding,
    pub show_encoding: bool,
    pub error: Option<String>,
}

const RESOLUTION_PRESETS: [(&str, u32, u32); 6] = [
    ("4K UHD", 3840, 2160),
    ("1080p", 1920, 1080),
    ("720p", 1280, 720),
    ("Vertical", 1080, 1920),
    ("Square", 1080, 1080),
    ("4:5", 1080, 1350),
];

const MAX_DIGITS: usize = 4;

pub fn fps_label(r: FrameRate) -> String {
    if r.den == 1 { format!("{}", r.num) } else { format!("{:.3}", r.as_f64()).trim_end_matches('0').to_string() }
}

impl AppState {
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        self.cancel_drag(cx);
        let tl = self.timeline();
        self.settings = Some(SettingsDraft {
            width: tl.width.to_string(),
            height: tl.height.to_string(),
            editing: None,
            frame_rate: tl.frame_rate,
            encoding: tl.encoding,
            show_encoding: !tl.encoding.is_default(),
            error: None,
        });
        window.focus(&self.settings_focus);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    /// Validates the draft and applies only what changed.
    pub fn apply_settings_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.settings.clone() else { return };
        let parse = |s: &str, name: &str| -> Result<u32, String> {
            s.parse::<u32>().map_err(|_| format!("Enter a {name} in pixels"))
        };
        let (w, h) = match (parse(&d.width, "width"), parse(&d.height, "height")) {
            (Ok(w), Ok(h)) => (w, h),
            (Err(e), _) | (_, Err(e)) => {
                self.set_settings_error(e, cx);
                return;
            }
        };
        let tl = self.timeline();
        let change = SettingsChange {
            width: (w != tl.width).then_some(w),
            height: (h != tl.height).then_some(h),
            frame_rate: (d.frame_rate != tl.frame_rate).then_some(d.frame_rate),
            encoding: (d.encoding != tl.encoding).then_some(d.encoding),
        };
        if change == SettingsChange::default() {
            self.close_settings(window, cx);
            return;
        }
        match self.apply(Command::SetProjectSettings { change }, cx) {
            Ok(_) => {
                self.close_settings(window, cx);
                self.info("Project settings updated", cx);
            }
            Err(e) => self.set_settings_error(e.to_string(), cx),
        }
    }

    fn set_settings_error(&mut self, e: String, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.settings {
            d.error = Some(e);
            cx.notify();
        }
    }

    fn update_draft(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut SettingsDraft)) {
        if let Some(d) = &mut self.settings {
            f(d);
            d.error = None;
            cx.notify();
        }
    }

    fn on_settings_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.platform || ks.modifiers.control {
            return; // let cmd shortcuts through
        }
        cx.stop_propagation();
        match ks.key.as_str() {
            "escape" => return self.close_settings(window, cx),
            "enter" => return self.apply_settings_draft(window, cx),
            "tab" => {
                return self.update_draft(cx, |d| {
                    d.editing = match d.editing {
                        Some(Field::Width) => Some(Field::Height),
                        _ => Some(Field::Width),
                    }
                });
            }
            _ => {}
        }
        let key = ks.key.clone();
        self.update_draft(cx, |d| {
            let Some(field) = d.editing else { return };
            let text = match field {
                Field::Width => &mut d.width,
                Field::Height => &mut d.height,
            };
            if key == "backspace" {
                text.pop();
            } else if key.len() == 1 && key.chars().all(|c| c.is_ascii_digit()) && text.len() < MAX_DIGITS {
                if text == "0" {
                    text.clear();
                }
                text.push_str(&key);
            }
        });
    }
}

// ----------------------------------------------------------------------
// Rendering
// ----------------------------------------------------------------------

pub(crate) fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py(px(3.0))
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .border_1()
        .border_color(if active { c(theme::ACCENT) } else { c(theme::BORDER) })
        .bg(if active { with_alpha(c(theme::ACCENT), 0.25) } else { c(theme::PANEL_2) })
        .text_color(if active { c(0xffffff) } else { c(theme::TEXT) })
        .hover(|s| s.border_color(c(theme::ACCENT)))
        .child(label.into())
}

pub(crate) fn section(title: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_xs().text_color(c(theme::TEXT_DIM)).child(title.to_uppercase()))
}

pub(crate) fn button(id: &'static str, label: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_4()
        .py(px(5.0))
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .bg(if primary { c(theme::ACCENT) } else { c(theme::PANEL_2) })
        .text_color(c(0xffffff))
        .hover(|s| s.opacity(0.85))
        .child(label)
}

pub fn render_settings(state: &AppState, cx: &mut Context<AppState>) -> Option<AnyElement> {
    let d = state.settings.as_ref()?;
    let tl = state.timeline();
    let has_clips = tl.tracks.iter().any(|t| !t.clips.is_empty());

    let field = |f: Field, text: &str| {
        let editing = d.editing == Some(f);
        let id = if f == Field::Width { "field-w" } else { "field-h" };
        div()
            .id(id)
            .w(px(96.0))
            .h(px(30.0))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(if editing { c(theme::ACCENT) } else { c(theme::BORDER) })
            .bg(c(theme::BG))
            .font_family("Menlo")
            .text_sm()
            .cursor_text()
            .child(text.to_string())
            .when(editing, |el| el.child(div().w(px(1.5)).h(px(16.0)).ml(px(1.0)).bg(c(theme::ACCENT))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.settings_focus);
                    this.update_draft(cx, |d| d.editing = Some(f));
                }),
            )
    };

    // --- Resolution ---
    let cur = (d.width.parse::<u32>().ok(), d.height.parse::<u32>().ok());
    let presets = RESOLUTION_PRESETS.iter().enumerate().map(|(i, (name, w, h))| {
        let (w, h) = (*w, *h);
        chip(("res", i), format!("{name}  {w}×{h}"), cur == (Some(w), Some(h))).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.update_draft(cx, |d| {
                    d.width = w.to_string();
                    d.height = h.to_string();
                    d.editing = None;
                });
            }),
        )
    });
    let resolution = section("Resolution")
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_sm().text_color(c(theme::TEXT_DIM)).child("W"))
                .child(field(Field::Width, &d.width))
                .child(div().text_color(c(theme::TEXT_DIM)).child("×"))
                .child(div().text_sm().text_color(c(theme::TEXT_DIM)).child("H"))
                .child(field(Field::Height, &d.height))
                .child(div().text_xs().text_color(c(theme::TEXT_DIM)).child(format!(
                    "even, {MIN_DIMENSION}–{MAX_DIMENSION} px"
                ))),
        )
        .child(div().flex().flex_wrap().gap_1p5().children(presets));

    // --- Frame rate ---
    let rates = FRAME_RATE_PRESETS.iter().enumerate().map(|(i, r)| {
        let r = *r;
        chip(("fps", i), fps_label(r), d.frame_rate == r).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.update_draft(cx, |d| {
                    d.frame_rate = r;
                    d.editing = None;
                });
            }),
        )
    });
    let rate_changed = d.frame_rate != tl.frame_rate;
    let frame_rate = section("Frame rate (fps)")
        .child(div().flex().flex_wrap().gap_1p5().children(rates))
        .when(!FRAME_RATE_PRESETS.contains(&d.frame_rate), |s| {
            s.child(div().text_xs().text_color(c(theme::TEXT_DIM)).child(format!(
                "Current: {} fps (custom)",
                fps_label(d.frame_rate)
            )))
        })
        .when(rate_changed && has_clips, |s| {
            s.child(div().text_xs().text_color(c(0xffcf6b)).child(
                "Clips will be re-timed to the new frame grid (positions kept in seconds, rounded to whole frames).",
            ))
        });

    // --- Encoding ---
    let enc = d.encoding;
    let mut encoding = section("Export encoding").child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().text_sm().child(enc.summary()))
            .when(enc.is_default(), |el| {
                el.child(div().text_xs().text_color(c(0x9fd3a8)).child("Default"))
            })
            .child(
                chip("enc-toggle", if d.show_encoding { "Hide" } else { "Change…" }, false).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.update_draft(cx, |d| d.show_encoding = !d.show_encoding)
                    }),
                ),
            ),
    );
    if d.show_encoding {
        let codecs = VideoCodec::ALL.iter().enumerate().map(|(i, v)| {
            let v = *v;
            chip(("codec", i), v.label(), enc.video_codec == v).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.update_draft(cx, |d| d.encoding.video_codec = v)
                }),
            )
        });
        let prores = enc.video_codec == VideoCodec::ProRes;
        let qualities = Quality::ALL.iter().enumerate().map(|(i, q)| {
            let q = *q;
            chip(("q", i), format!("{} (CRF {})", q.label(), q.crf()), enc.quality == q).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| this.update_draft(cx, |d| d.encoding.quality = q)),
            )
        });
        let bitrates = Encoding::AUDIO_BITRATES.iter().enumerate().map(|(i, k)| {
            let k = *k;
            chip(("ab", i), format!("{k} kb/s"), enc.audio_bitrate_kbps == k).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.update_draft(cx, |d| d.encoding.audio_bitrate_kbps = k)
                }),
            )
        });
        let row = |label: &'static str| {
            div().flex().items_center().gap_1p5().child(
                div().w(px(64.0)).text_xs().text_color(c(theme::TEXT_DIM)).child(label),
            )
        };
        encoding = encoding
            .child(row("Codec").children(codecs))
            .when(!prores, |s| {
                s.child(row("Quality").children(qualities)).child(row("Audio").children(bitrates))
            })
            .child(
                div().flex().child(
                    chip("enc-reset", "Reset to default", false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            this.update_draft(cx, |d| d.encoding = Encoding::default())
                        }),
                    ),
                ),
            );
    }

    let error = d.error.clone();
    let panel = div()
        .id("settings-panel")
        .w(px(540.0))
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
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                window.focus(&this.settings_focus);
                this.update_draft(cx, |d| d.editing = None);
            }),
        )
        .child(
            div()
                .flex()
                .items_baseline()
                .gap_2()
                .child(div().text_lg().child("Project Settings"))
                .child(div().text_xs().text_color(c(theme::TEXT_DIM)).child("Enter to apply · Esc to cancel")),
        )
        .child(resolution)
        .child(frame_rate)
        .child(encoding)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(c(theme::ERROR))
                        .children(error),
                )
                .child(button("settings-cancel", "Cancel", false).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.close_settings(window, cx)
                    }),
                ))
                .child(button("settings-apply", "Apply", true).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.apply_settings_draft(window, cx)
                    }),
                )),
        );

    Some(
        div()
            .id("settings-overlay")
            .key_context("ProjectSettings")
            .track_focus(&state.settings_focus)
            .on_key_down(cx.listener(AppState::on_settings_key))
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
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.close_settings(window, cx)),
            )
            .child(panel)
            .into_any_element(),
    )
}
