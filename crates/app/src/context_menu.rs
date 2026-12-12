//! Right-click context menus, rendered as an absolutely positioned overlay.
//! A full-window transparent layer underneath the menu dismisses it on any
//! outside click; Escape dismisses it too (see `main.rs`).

use gpui::prelude::*;
use gpui::*;
use timeline::{ClipId, Command, TrackId};

use crate::state::AppState;
use crate::theme::{self, c};

#[derive(Clone, Debug)]
pub enum MenuAction {
    SeparateAudio(ClipId),
    SplitAtPlayhead(ClipId),
    DeleteClip(ClipId),
    ColorClip(ClipId),
    AddAdjustmentLayer,
    DeleteGap(timeline::Gap),
    DeleteAllGaps,
    DeleteAllGapsInTrack(TrackId),
    AddTrack(Option<usize>),
    DeleteTrack(TrackId),
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: SharedString,
    pub enabled: bool,
    pub action: MenuAction,
}

impl MenuItem {
    pub fn new(label: &'static str, enabled: bool, action: MenuAction) -> Self {
        Self {
            label: label.into(),
            enabled,
            action,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ContextMenu {
    pub position: Point<Pixels>,
    pub items: Vec<MenuItem>,
}

impl AppState {
    pub fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<MenuItem>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = Some(ContextMenu { position, items });
        cx.notify();
    }

    pub fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn run_menu_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        self.context_menu = None;
        match action {
            MenuAction::SeparateAudio(clip) => {
                if self.apply(Command::SeparateAudio { clip }, cx).is_ok() {
                    self.info("Audio separated", cx);
                }
            }
            MenuAction::SplitAtPlayhead(clip) => {
                let at = self.playhead;
                if self.apply(Command::SplitClip { clip, at }, cx).is_ok() {
                    self.info("Split", cx);
                }
            }
            MenuAction::DeleteClip(clip) => {
                if self.apply(Command::DeleteClip { clip }, cx).is_ok() {
                    self.selected_clips.retain(|c| *c != clip);
                }
            }
            MenuAction::ColorClip(clip) => {
                self.selected_clips = vec![clip];
                self.open_color_panel(cx);
            }
            MenuAction::AddAdjustmentLayer => self.add_adjustment_layer(cx),
            MenuAction::DeleteGap(gap) => self.close_gap(gap, cx),
            MenuAction::DeleteAllGaps => {
                if let Ok(timeline::Outcome::Count { count }) =
                    self.apply(Command::DeleteAllGaps, cx)
                {
                    self.info(
                        format!("Removed {count} gap{}", if count == 1 { "" } else { "s" }),
                        cx,
                    );
                }
            }
            MenuAction::DeleteAllGapsInTrack(track) => {
                if let Ok(timeline::Outcome::Count { count }) =
                    self.apply(Command::DeleteAllGapsInTrack { track }, cx)
                {
                    self.info(
                        format!(
                            "Removed {count} gap{} in track",
                            if count == 1 { "" } else { "s" }
                        ),
                        cx,
                    );
                }
            }
            MenuAction::AddTrack(index) => self.add_track(index, cx),
            MenuAction::DeleteTrack(track) => {
                let _ = self.apply(Command::RemoveTrack { track }, cx);
            }
        }
        cx.notify();
    }
}

/// The overlay element (empty when no menu is open).
pub fn render_context_menu(
    state: &AppState,
    window: &Window,
    cx: &mut Context<AppState>,
) -> Option<AnyElement> {
    let menu = state.context_menu.as_ref()?;
    let viewport = window.viewport_size();
    let menu_w = 220.0;
    let item_h = 26.0;
    let menu_h = menu.items.len() as f32 * item_h + 8.0;
    let x = f32::from(menu.position.x)
        .min(f32::from(viewport.width) - menu_w - 4.0)
        .max(0.0);
    let y = f32::from(menu.position.y)
        .min(f32::from(viewport.height) - menu_h - 4.0)
        .max(0.0);

    let items = menu.items.iter().enumerate().map(|(i, item)| {
        let action = item.action.clone();
        let enabled = item.enabled;
        div()
            .id(("ctx-item", i))
            .h(px(item_h))
            .px_3()
            .flex()
            .items_center()
            .rounded_sm()
            .text_sm()
            .text_color(if enabled { c(theme::TEXT) } else { c(0x5a5f69) })
            .when(enabled, |d| {
                d.hover(|s| s.bg(c(theme::ACCENT)).text_color(c(0xffffff)))
                    .cursor_pointer()
            })
            .child(item.label.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if enabled {
                        this.run_menu_action(action.clone(), cx);
                    }
                }),
            )
    });

    Some(
        div()
            .id("ctx-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.close_context_menu(cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.close_context_menu(cx)),
            )
            .on_scroll_wheel(
                cx.listener(|this, _: &ScrollWheelEvent, _, cx| this.close_context_menu(cx)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(menu_w))
                    .p_1()
                    .bg(c(theme::PANEL_2))
                    .border_1()
                    .border_color(c(theme::BORDER))
                    .rounded_md()
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(items),
            )
            .into_any_element(),
    )
}
