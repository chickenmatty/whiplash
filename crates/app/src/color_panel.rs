//! Color panel: the colour correction of the selected clip, beside the
//! preview.
//!
//! * **Scope.** A video or image clip is graded on its own ("This clip") or
//!   through its source, which every clip of that media shares ("All clips
//!   of …", `SetMediaColor`). An adjustment-layer clip grades the tracks
//!   below it.
//! * **Editing.** Sliders (Light: exposure, contrast, highlights, shadows;
//!   Color: hue, saturation, lightness) and a curve editor (RGB, R, G, B).
//!   While a drag is in progress the change lives in `ColorPanel::live` and
//!   only the preview sees it ([`display_timeline`]); releasing the mouse
//!   applies one `SetClipColor` / `SetMediaColor`, so a drag is one undo
//!   step. Double-click a slider to reset it; in the curve, click to add a
//!   point, drag to move it, double- or right-click to remove it.
//! * **Color ranges.** Hue / saturation / lightness for the pixels of one hue
//!   range: the six presets (Reds … Magentas) or custom ranges. A custom
//!   range's centre comes from the hue strip (click or drag), a hex field
//!   (`ColorHex` key context while typing) or the eyedropper, which samples
//!   the viewer (the picture under the cursor before colour ranges, see
//!   [`AppState::pick_color`]). Its width is a slider.
//! * **Adjustment layers.** "Add Adjustment Layer" (here, in the Timeline
//!   menu and the clip menu) covers the selected clips (or 5 s at the
//!   playhead) on the track above them.

use std::borrow::Cow;
use std::collections::HashMap;

use gpui::prelude::*;
use gpui::*;
use timeline::color::{self as tc, Param};
use timeline::{Clip, ClipId, ClipKind, ColorCorrection, ColorPreset, ColorRange, ColorTarget, Command, CurvePoint, Editor, MediaId, Timeline};

use crate::state::AppState;
use crate::theme::{self, c, with_alpha};

pub const PANEL_W: f32 = 300.0;
const CURVE_H: f32 = 210.0;
/// Pick radius for curve points, in pixels.
const PICK_PX: f32 = 9.0;
/// Closest two curve points may get in x.
const MIN_GAP: f32 = 0.01;

/// Which document correction the panel edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GradeTarget {
    Clip(ClipId),
    Media(MediaId),
}

impl GradeTarget {
    pub fn get(self, tl: &Timeline) -> ColorCorrection {
        match self {
            GradeTarget::Clip(c) => tl.clip(c).ok().and_then(|c| c.color.clone()),
            GradeTarget::Media(m) => tl.media(m).ok().and_then(|m| m.color.clone()),
        }
        .unwrap_or_default()
    }

    pub fn command(self, color: ColorCorrection) -> Command {
        let color = (!color.is_identity()).then_some(color);
        match self {
            GradeTarget::Clip(clip) => Command::SetClipColor { clip, color },
            GradeTarget::Media(media) => Command::SetMediaColor { media, color },
        }
    }
}

/// A slider: a global field, or a field of the selected colour range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Knob {
    Global(Param),
    RangeHue,
    RangeSaturation,
    RangeLightness,
    RangeWidth,
}

impl Knob {
    fn name(self) -> &'static str {
        match self {
            Knob::Global(p) => p.name(),
            Knob::RangeHue => "Hue",
            Knob::RangeSaturation => "Saturation",
            Knob::RangeLightness => "Lightness",
            Knob::RangeWidth => "Width",
        }
    }

    fn range(self) -> (f32, f32) {
        match self {
            Knob::Global(p) => p.range(),
            Knob::RangeHue => tc::HUE_RANGE,
            Knob::RangeSaturation | Knob::RangeLightness => tc::UNIT_RANGE,
            Knob::RangeWidth => tc::WIDTH_RANGE,
        }
    }

    /// Value a double-click resets to.
    fn neutral(self) -> f32 {
        match self {
            Knob::RangeWidth => tc::DEFAULT_CUSTOM_WIDTH,
            _ => 0.0,
        }
    }

    fn fmt(self, v: f32) -> String {
        match self {
            Knob::Global(p) => fmt_value(p, v),
            Knob::RangeHue => format!("{v:+.0}°"),
            Knob::RangeWidth => format!("{v:.0}°"),
            _ => format!("{:+.0}", v * 100.0),
        }
    }

    fn get(self, cc: &ColorCorrection, sel: RangeSel) -> f32 {
        let range = || match sel {
            RangeSel::Preset(p) => cc.preset(p).copied(),
            RangeSel::Custom(i) => cc.colors.get(i).copied(),
        };
        match self {
            Knob::Global(p) => cc.get(p),
            Knob::RangeHue => range().map_or(0.0, |r| r.hue),
            Knob::RangeSaturation => range().map_or(0.0, |r| r.saturation),
            Knob::RangeLightness => range().map_or(0.0, |r| r.lightness),
            Knob::RangeWidth => range().map_or(tc::DEFAULT_CUSTOM_WIDTH, |r| r.target.width()),
        }
    }

    fn set(self, cc: &mut ColorCorrection, sel: RangeSel, v: f32) {
        let (lo, hi) = self.range();
        let v = v.clamp(lo, hi);
        if let Knob::Global(p) = self {
            return cc.set(p, v);
        }
        let range = match sel {
            RangeSel::Preset(p) => cc.preset_mut(p),
            RangeSel::Custom(i) => match cc.colors.get_mut(i) {
                Some(r) => r,
                None => return,
            },
        };
        match self {
            Knob::RangeHue => range.hue = v,
            Knob::RangeSaturation => range.saturation = v,
            Knob::RangeLightness => range.lightness = v,
            Knob::RangeWidth => {
                if let ColorTarget::Custom { width, .. } = &mut range.target {
                    *width = v;
                }
            }
            Knob::Global(_) => {}
        }
    }
}

/// The colour range the panel edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeSel {
    Preset(ColorPreset),
    /// Index into `ColorCorrection::colors` (a custom range).
    Custom(usize),
}

impl Default for RangeSel {
    fn default() -> Self {
        RangeSel::Preset(ColorPreset::Reds)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hit {
    Slider(Knob),
    Curve,
    /// The hue strip of a custom range.
    HueStrip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PanelDrag {
    Slider(Knob),
    /// Index into the dragged channel's points.
    CurvePoint(usize),
    HueStrip,
}

/// Swatch colour of a hue (full saturation, mid lightness).
fn hue_color(h: f32) -> Hsla {
    let [r, g, b] = tc::hsl_to_rgb([h, 1.0, 0.5]);
    Rgba { r, g, b, a: 1.0 }.into()
}

fn hue_hex(h: f32) -> String {
    tc::to_hex(tc::hsl_to_rgb([h, 1.0, 0.5]))
}

#[derive(Default)]
pub struct ColorPanel {
    pub open: bool,
    /// Edit the source (media) correction instead of the clip's.
    pub source_scope: bool,
    /// Curve channel shown: 0 = RGB, 1 = R, 2 = G, 3 = B.
    pub channel: usize,
    /// Uncommitted value during a drag.
    pub live: Option<(GradeTarget, ColorCorrection)>,
    pub drag: Option<PanelDrag>,
    /// Where sliders and the curve were painted (window coordinates).
    pub bounds: HashMap<Hit, Bounds<Pixels>>,
    /// Colour range shown in the Color ranges section.
    pub range: RangeSel,
    /// Text of the hex field while it is being typed in.
    pub hex: Option<String>,
    /// The eyedropper is armed: the next click on the viewer picks a colour.
    pub picking: bool,
}

/// The document as the preview should show it: with the panel's live
/// value applied to a scratch copy (the document itself is untouched).
pub fn display_timeline<'a>(editor: &'a Editor, live: &Option<(GradeTarget, ColorCorrection)>) -> Cow<'a, Timeline> {
    match live {
        None => Cow::Borrowed(editor.timeline()),
        Some((target, value)) => {
            let mut scratch = editor.timeline().clone();
            match target.command(value.clone()).apply_to(&mut scratch) {
                Ok(_) => Cow::Owned(scratch),
                Err(_) => Cow::Borrowed(editor.timeline()),
            }
        }
    }
}

fn fmt_value(p: Param, v: f32) -> String {
    match p {
        Param::Exposure => format!("{v:+.2}"),
        Param::Hue => format!("{v:+.0}°"),
        _ => format!("{:+.0}", v * 100.0),
    }
}

impl AppState {
    /// The clip the panel shows: the first selected clip that can be graded.
    pub fn color_clip(&self) -> Option<&Clip> {
        let tl = self.timeline();
        self.selected_clips.iter().filter_map(|id| tl.clip(*id).ok()).find(|c| c.can_grade())
    }

    pub fn color_target(&self) -> Option<GradeTarget> {
        let clip = self.color_clip()?;
        Some(if self.color.source_scope && clip.has_picture() { GradeTarget::Media(clip.media) } else { GradeTarget::Clip(clip.id) })
    }

    /// Current value of the target, including an uncommitted drag.
    fn color_value(&self, target: GradeTarget) -> ColorCorrection {
        match &self.color.live {
            Some((t, v)) if *t == target => v.clone(),
            _ => target.get(self.timeline()),
        }
    }

    pub fn toggle_color_panel(&mut self, cx: &mut Context<Self>) {
        self.color.open = !self.color.open;
        self.color.live = None;
        self.color.drag = None;
        cx.notify();
    }

    pub fn open_color_panel(&mut self, cx: &mut Context<Self>) {
        self.color.open = true;
        cx.notify();
    }

    fn commit_color(&mut self, target: GradeTarget, mut value: ColorCorrection, cx: &mut Context<Self>) {
        self.color.live = None;
        value.tidy();
        let _ = self.apply(target.command(value), cx);
    }

    /// Adds an adjustment layer over the selected clips (or 5 s at the
    /// playhead): on the track just above them if that range is free there
    /// and the track holds only adjustment layers, else on a new track
    /// inserted above them. Selects it and opens the panel.
    pub fn add_adjustment_layer(&mut self, cx: &mut Context<Self>) {
        let tl = self.timeline();
        let picked: Vec<(usize, &Clip)> =
            self.selected_clips.iter().filter_map(|id| Some((tl.locate(*id).ok()?.0, tl.clip(*id).ok()?))).collect();
        let (start, duration) = match (picked.iter().map(|(_, c)| c.start).min(), picked.iter().map(|(_, c)| c.end()).max()) {
            (Some(a), Some(b)) => (a, Some(b - a)),
            _ => (self.playhead, None),
        };
        let top = picked
            .iter()
            .map(|(t, _)| *t)
            .min()
            .or_else(|| self.selected_track.and_then(|t| tl.track_index(t).ok()))
            .unwrap_or(0);
        let end = start + duration.unwrap_or_else(|| tl.frame_rate.seconds_to_frame_round(timeline::DEFAULT_IMAGE_SECONDS));
        let above = top.checked_sub(1).map(|i| &tl.tracks[i]).filter(|t| {
            t.clips.iter().all(|c| c.kind == ClipKind::Adjustment) && t.clips.iter().all(|c| c.end() <= start || c.start >= end)
        });
        let cmd = Command::AddAdjustmentLayer {
            track: above.map(|t| t.id),
            index: above.is_none().then_some(top),
            start,
            duration,
            color: None,
        };
        if let Ok(timeline::Outcome::Clip { clip }) = self.apply(cmd, cx) {
            self.selected_clips = vec![clip];
            self.selected_gap = None;
            self.selected_track = self.timeline().clip_track(clip).ok();
            self.color.open = true;
            self.info("Added an adjustment layer: its colour correction applies to the tracks below", cx);
        }
    }

    // ------------------------------------------------------------------
    // Color ranges
    // ------------------------------------------------------------------

    /// Adds a custom colour range at hue `h` (or changes the selected custom
    /// range's hue) and commits it.
    pub fn set_custom_range_hue(&mut self, h: f32, cx: &mut Context<Self>) {
        let Some(target) = self.color_target() else { return };
        let mut value = self.color_value(target);
        match self.color.range {
            RangeSel::Custom(i) if i < value.colors.len() => set_custom_hue(&mut value, i, h),
            _ => {
                if value.colors.len() >= tc::MAX_COLOR_RANGES {
                    self.info("A grade has at most 16 colour ranges", cx);
                    return;
                }
                value.colors.push(ColorRange::new(ColorTarget::Custom { hue: h.rem_euclid(360.0).min(359.9), width: tc::DEFAULT_CUSTOM_WIDTH }));
                self.color.range = RangeSel::Custom(value.colors.len() - 1);
            }
        }
        self.commit_color(target, value, cx);
    }

    fn add_custom_range(&mut self, cx: &mut Context<Self>) {
        self.color.range = RangeSel::Preset(ColorPreset::Reds);
        self.set_custom_range_hue(30.0, cx);
    }

    fn remove_custom_range(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(target) = self.color_target() else { return };
        let mut value = self.color_value(target);
        if i < value.colors.len() {
            value.colors.remove(i);
        }
        self.color.range = RangeSel::default();
        self.commit_color(target, value, cx);
    }

    fn on_hex_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.platform || ks.modifiers.control {
            return;
        }
        cx.stop_propagation();
        let Some(text) = self.color.hex.as_mut() else { return };
        match ks.key.as_str() {
            "escape" => {
                self.color.hex = None;
                window.focus(&self.focus);
            }
            "enter" => {
                let text = text.clone();
                self.color.hex = None;
                window.focus(&self.focus);
                match tc::parse_hex(&text).map(tc::hue_of) {
                    Some(Some(h)) => self.set_custom_range_hue(h, cx),
                    Some(None) => self.error(format!("{text} is grey, it has no hue to select: pick a coloured one"), cx),
                    None => self.error(format!("{text:?} is not a hex colour (#rrggbb or #rgb)"), cx),
                }
            }
            "backspace" => {
                text.pop();
            }
            k if k.len() == 1 && k.chars().all(|c| c.is_ascii_hexdigit() || c == '#') && text.len() < 7 => text.push_str(k),
            _ => {}
        }
        cx.notify();
    }

    /// Arms (or disarms) the eyedropper.
    fn toggle_picking(&mut self, cx: &mut Context<Self>) {
        self.color.picking = !self.color.picking;
        if self.color.picking {
            self.info("Click the viewer to pick a colour (Esc cancels)", cx);
        }
        cx.notify();
    }

    /// Eyedropper: the colour of the top-most opaque picture at `pos` in the
    /// viewer, as the colour-range stage sees it (the layer's corrections
    /// applied without their colour ranges), becomes a custom range's hue.
    pub fn pick_color(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.color.picking = false;
        let frame = crate::preview::contain(self.preview_bounds, self.timeline().width.max(1) as f32, self.timeline().height.max(1) as f32);
        let mut found = None;
        for (f, chain) in self.pick_layers.iter().rev() {
            let b = crate::preview::contain(frame, f.width as f32, f.height as f32);
            if !b.contains(&pos) {
                continue;
            }
            let x = (f32::from(pos.x - b.origin.x) / f32::from(b.size.width) * f.width as f32) as u32;
            let y = (f32::from(pos.y - b.origin.y) / f32::from(b.size.height) * f.height as f32) as u32;
            let (x, y) = (x.min(f.width - 1), y.min(f.height - 1));
            let px = f.image.get_pixel(x, y).0; // BGRA
            if px[3] < 128 {
                continue;
            }
            let grades: Vec<tc::Grade> = chain
                .iter()
                .map(|c| {
                    let mut c = c.clone();
                    c.colors.clear();
                    tc::Grade::new(&c)
                })
                .collect();
            let rgb = [px[2], px[1], px[0]].map(|v| v as f32 / 255.0);
            found = Some(tc::eval_chain(&grades, rgb));
            break;
        }
        match found {
            None => self.info("Nothing under the cursor to pick from", cx),
            Some(rgb) => match tc::hue_of(rgb) {
                Some(h) => {
                    self.set_custom_range_hue(h, cx);
                    self.info(format!("Picked {} (hue {h:.0}°)", tc::to_hex(rgb)), cx);
                }
                None => self.error(format!("{} is grey, it has no hue to select: pick a coloured pixel", tc::to_hex(rgb)), cx),
            },
        }
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    fn color_down(&mut self, hit: Hit, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(target) = self.color_target() else { return };
        let Some(b) = self.color.bounds.get(&hit).copied() else { return };
        let mut value = self.color_value(target);
        match hit {
            Hit::Slider(k) => {
                let sel = self.color.range;
                if ev.click_count >= 2 {
                    k.set(&mut value, sel, k.neutral());
                    self.color.drag = None;
                    self.commit_color(target, value, cx);
                    return;
                }
                k.set(&mut value, sel, slider_value(k, b, ev.position));
                self.color.drag = Some(PanelDrag::Slider(k));
            }
            Hit::HueStrip => {
                let RangeSel::Custom(i) = self.color.range else { return };
                set_custom_hue(&mut value, i, strip_hue(b, ev.position));
                self.color.drag = Some(PanelDrag::HueStrip);
            }
            Hit::Curve => {
                let ch = self.color.channel;
                let mut pts = value.curves.channel(ch).points();
                let (x, y) = curve_xy(b, ev.position);
                let near = pts
                    .iter()
                    .enumerate()
                    .map(|(i, q)| (i, point_px(b, *q)))
                    .map(|(i, p)| (i, f32::from(p.x - ev.position.x).hypot(f32::from(p.y - ev.position.y))))
                    .filter(|(_, d)| *d <= PICK_PX)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(i, _)| i);
                let remove = ev.button == MouseButton::Right || ev.click_count >= 2;
                match near {
                    Some(i) if remove => {
                        if pts.len() > 2 {
                            pts.remove(i);
                        }
                        value.curves.channel_mut(ch).0 = pts;
                        self.color.drag = None;
                        self.commit_color(target, value, cx);
                        return;
                    }
                    Some(i) => self.color.drag = Some(PanelDrag::CurvePoint(i)),
                    None if remove => return,
                    None => {
                        if pts.len() >= timeline::color::MAX_CURVE_POINTS {
                            self.info("A curve has at most 16 points", cx);
                            return;
                        }
                        let i = pts.partition_point(|q| q.x < x);
                        let clash = pts.get(i).is_some_and(|q| q.x - x < MIN_GAP)
                            || i.checked_sub(1).and_then(|j| pts.get(j)).is_some_and(|q| x - q.x < MIN_GAP);
                        if clash {
                            return;
                        }
                        pts.insert(i, CurvePoint::new(x, y));
                        value.curves.channel_mut(ch).0 = pts;
                        self.color.drag = Some(PanelDrag::CurvePoint(i));
                    }
                }
            }
        }
        self.color.live = Some((target, value));
        cx.notify();
    }

    fn color_drag_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let (Some(drag), Some((target, mut value))) = (self.color.drag, self.color.live.clone()) else { return };
        match drag {
            PanelDrag::Slider(k) => {
                let Some(b) = self.color.bounds.get(&Hit::Slider(k)).copied() else { return };
                k.set(&mut value, self.color.range, slider_value(k, b, ev.position));
            }
            PanelDrag::HueStrip => {
                let (Some(b), RangeSel::Custom(i)) = (self.color.bounds.get(&Hit::HueStrip).copied(), self.color.range) else { return };
                set_custom_hue(&mut value, i, strip_hue(b, ev.position));
            }
            PanelDrag::CurvePoint(i) => {
                let Some(b) = self.color.bounds.get(&Hit::Curve).copied() else { return };
                let (x, y) = curve_xy(b, ev.position);
                let curve = value.curves.channel_mut(self.color.channel);
                let mut pts = curve.points();
                if i >= pts.len() {
                    return;
                }
                let lo = if i == 0 { 0.0 } else { pts[i - 1].x + MIN_GAP };
                let hi = if i + 1 == pts.len() { 1.0 } else { pts[i + 1].x - MIN_GAP };
                pts[i] = CurvePoint::new(x.clamp(lo, hi.max(lo)), y);
                curve.0 = pts;
            }
        }
        self.color.live = Some((target, value));
        cx.notify();
    }

    fn color_drag_end(&mut self, cx: &mut Context<Self>) {
        if self.color.drag.take().is_none() {
            return;
        }
        if let Some((target, value)) = self.color.live.take() {
            self.commit_color(target, value, cx);
        }
    }
}

fn slider_value(k: Knob, b: Bounds<Pixels>, pos: Point<Pixels>) -> f32 {
    let (lo, hi) = k.range();
    let w = f32::from(b.size.width).max(1.0);
    let t = (f32::from(pos.x - b.origin.x) / w).clamp(0.0, 1.0);
    let v = lo + (hi - lo) * t;
    // A small detent at the neutral value.
    if (v - k.neutral()).abs() < (hi - lo) * 0.015 { k.neutral() } else { v }
}

fn strip_hue(b: Bounds<Pixels>, pos: Point<Pixels>) -> f32 {
    let t = f32::from(pos.x - b.origin.x) / f32::from(b.size.width).max(1.0);
    (t.clamp(0.0, 1.0) * 360.0).min(359.5)
}

fn set_custom_hue(cc: &mut ColorCorrection, i: usize, h: f32) {
    if let Some(ColorRange { target: ColorTarget::Custom { hue, .. }, .. }) = cc.colors.get_mut(i) {
        *hue = h.rem_euclid(360.0).min(359.9);
    }
}

fn curve_xy(b: Bounds<Pixels>, pos: Point<Pixels>) -> (f32, f32) {
    let x = f32::from(pos.x - b.origin.x) / f32::from(b.size.width).max(1.0);
    let y = 1.0 - f32::from(pos.y - b.origin.y) / f32::from(b.size.height).max(1.0);
    (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
}

fn point_px(b: Bounds<Pixels>, q: CurvePoint) -> Point<Pixels> {
    point(b.origin.x + b.size.width * q.x, b.origin.y + b.size.height * (1.0 - q.y))
}

const CHANNELS: [(&str, u32); 4] = [("RGB", 0xd8dbe2), ("R", 0xff6b6b), ("G", 0x5fd38a), ("B", 0x5aa2ff)];

fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py(px(3.0))
        .rounded_sm()
        .text_xs()
        .cursor_pointer()
        .bg(if active { c(theme::ACCENT) } else { c(theme::PANEL_2) })
        .text_color(c(theme::TEXT))
        .hover(|s| s.bg(with_alpha(c(theme::ACCENT), 0.7)))
        .child(label.into())
}

fn section(title: &'static str) -> Div {
    div().mt_3().mb_1().text_xs().text_color(c(theme::TEXT_DIM)).child(title.to_uppercase())
}

/// The panel element, or `None` when it is closed.
pub fn render_color_panel(state: &mut AppState, window: &Window, cx: &mut Context<AppState>) -> Option<AnyElement> {
    if !state.color.open {
        state.color.picking = false;
        return None;
    }
    if state.color.hex.is_some() && !state.color_hex_focus.is_focused(window) {
        state.color.hex = None;
    }
    let entity = cx.entity();
    let weak = entity.downgrade();
    // Global move / up while a slider or curve point is dragged.
    let tracker = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let w1 = weak.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    w1.update(cx, |s, cx| s.color_drag_move(ev, cx)).ok();
                }
            });
            let w2 = weak.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && matches!(ev.button, MouseButton::Left | MouseButton::Right) {
                    w2.update(cx, |s, cx| s.color_drag_end(cx)).ok();
                }
            });
        },
    )
    .absolute()
    .size_0();

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(div().text_sm().text_color(c(0xffffff)).child("Color"))
        .child(
            button("color-close", "×", false)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.toggle_color_panel(cx))),
        );

    let mut body = div().flex().flex_col().gap_1();
    let clip = state.color_clip().cloned();
    let target = state.color_target();
    match (clip, target) {
        (Some(clip), Some(target)) => {
            let tl = state.timeline();
            let value = state.color_value(target);
            let media_name = tl.media(clip.media).map(|m| m.name.clone()).unwrap_or_default();
            let siblings = tl.tracks.iter().flat_map(|t| &t.clips).filter(|c| c.media == clip.media && c.has_picture()).count();
            body = body.child(div().text_xs().text_color(c(theme::TEXT_DIM)).overflow_hidden().text_ellipsis().child(clip.name.clone()));
            if clip.kind == ClipKind::Adjustment {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(c(theme::TEXT))
                        .child("Adjustment layer: grades every track below it while it covers them."),
                );
            } else {
                let source = state.color.source_scope;
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .mt_1()
                        .child(
                            button("scope-clip", "This clip", !source).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    this.color.source_scope = false;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            button(
                                "scope-source",
                                format!("All {siblings} clip{} of this source", if siblings == 1 { "" } else { "s" }),
                                source,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    this.color.source_scope = true;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
                if source {
                    body = body.child(
                        div().text_xs().text_color(c(theme::TEXT_DIM)).child(format!("Applies to every clip of {media_name}, before each clip's own grade.")),
                    );
                }
            }

            body = body.child(section("Light"));
            for p in [Param::Exposure, Param::Contrast, Param::Highlights, Param::Shadows] {
                body = body.child(slider(Knob::Global(p), value.get(p), cx));
            }
            body = body.child(section("Curves")).child(curve_editor(state.color.channel, &value, cx));
            body = body.child(section("Color"));
            for p in [Param::Hue, Param::Saturation, Param::Lightness] {
                body = body.child(slider(Knob::Global(p), value.get(p), cx));
            }
            // A selection that no longer points at a custom range falls back to Reds.
            if let RangeSel::Custom(i) = state.color.range
                && !matches!(value.colors.get(i), Some(ColorRange { target: ColorTarget::Custom { .. }, .. }))
            {
                state.color.range = RangeSel::default();
            }
            body = body.child(section("Color ranges")).child(color_ranges(state, &value, cx));

            let mut actions = div().flex().flex_row().flex_wrap().gap_1().mt_3().child(
                button("color-reset", "Reset", false).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| this.commit_color(target, ColorCorrection::default(), cx)),
                ),
            );
            if let GradeTarget::Clip(id) = target {
                if clip.has_picture() && !value.is_identity() {
                    let media = clip.media;
                    let v = value.clone();
                    actions = actions.child(
                        button("color-to-source", "Use for all clips of this source", false).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                let cmd = Command::Batch {
                                    commands: vec![
                                        GradeTarget::Media(media).command(v.clone()),
                                        Command::SetClipColor { clip: id, color: None },
                                    ],
                                };
                                if this.apply(cmd, cx).is_ok() {
                                    this.color.source_scope = true;
                                    this.info("The grade now applies to every clip of this source", cx);
                                }
                            }),
                        ),
                    );
                }
            }
            body = body.child(actions);
        }
        _ => {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(c(theme::TEXT_DIM))
                    .child("Select a video, image or adjustment-layer clip to colour correct it."),
            );
        }
    }
    body = body.child(
        div().mt_3().flex().flex_row().child(
            button("color-add-adjustment", "Add Adjustment Layer", false)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.add_adjustment_layer(cx))),
        ),
    );

    Some(
        div()
            .id("color-panel")
            .w(px(PANEL_W))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .bg(c(theme::PANEL))
            .border_l_1()
            .border_color(c(theme::BORDER))
            .p_3()
            .text_color(c(theme::TEXT))
            .child(tracker)
            .child(header)
            .child(body)
            .into_any_element(),
    )
}

fn slider(p: Knob, v: f32, cx: &mut Context<AppState>) -> impl IntoElement {
    let entity = cx.entity();
    let (lo, hi) = p.range();
    let t = (v - lo) / (hi - lo);
    let zero = (p.neutral() - lo) / (hi - lo);
    let track = canvas(
        move |bounds, _, cx| {
            entity.update(cx, |s, _| {
                s.color.bounds.insert(Hit::Slider(p), bounds);
            })
        },
        move |b, _, window, _| {
            let w = f32::from(b.size.width);
            let mid_y = b.origin.y + b.size.height / 2.0;
            let line = |x0: f32, x1: f32, h: f32| Bounds::new(point(b.origin.x + px(x0), mid_y - px(h / 2.0)), size(px(x1 - x0), px(h)));
            window.paint_quad(fill(line(0.0, w, 3.0), c(theme::BORDER)));
            let (a, z) = ((t * w).min(zero * w), (t * w).max(zero * w));
            window.paint_quad(fill(line(a, z.max(a + 0.5), 3.0), c(theme::ACCENT)));
            window.paint_quad(fill(line(zero * w - 0.5, zero * w + 0.5, 9.0), c(theme::TEXT_DIM)));
            let k = 11.0;
            let knob = Bounds::new(point(b.origin.x + px(t * w - k / 2.0), mid_y - px(k / 2.0)), size(px(k), px(k)));
            window.paint_quad(fill(knob, c(0xffffff)).corner_radii(px(k / 2.0)));
        },
    )
    .h(px(16.0))
    .flex_1();
    div()
        .id(SharedString::from(format!("slider-{p:?}")))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(22.0))
        .cursor(CursorStyle::ResizeLeftRight)
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.color_down(Hit::Slider(p), ev, cx)))
        .child(div().w(px(72.0)).text_xs().child(p.name()))
        .child(track)
        .child(div().w(px(40.0)).text_xs().text_right().font_family("Menlo").text_color(c(theme::TEXT_DIM)).child(p.fmt(v)))
}

fn curve_editor(channel: usize, value: &ColorCorrection, cx: &mut Context<AppState>) -> impl IntoElement {
    let entity = cx.entity();
    let tabs = CHANNELS.iter().enumerate().fold(div().flex().flex_row().gap_1().mb_1(), |d, (i, (name, _))| {
        let changed = !value.curves.channel(i).is_identity();
        d.child(
            button(("curve-tab", i), if changed { format!("{name}•") } else { name.to_string() }, channel == i).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.color.channel = i;
                    cx.notify();
                }),
            ),
        )
    });
    let curve = value.curves.channel(channel).clone();
    let others: Vec<(timeline::Curve, u32)> =
        (0..4).filter(|i| *i != channel).map(|i| (value.curves.channel(i).clone(), CHANNELS[i].1)).collect();
    let color = CHANNELS[channel].1;
    let area = canvas(
        move |bounds, _, cx| {
            entity.update(cx, |s, _| {
                s.color.bounds.insert(Hit::Curve, bounds);
            })
        },
        move |b, _, window, _| {
            window.paint_quad(fill(b, c(theme::BG)));
            for i in 1..4 {
                let f = i as f32 / 4.0;
                let x = b.origin.x + b.size.width * f;
                let y = b.origin.y + b.size.height * f;
                window.paint_quad(fill(Bounds::new(point(x, b.origin.y), size(px(1.0), b.size.height)), c(theme::BORDER)));
                window.paint_quad(fill(Bounds::new(point(b.origin.x, y), size(b.size.width, px(1.0))), c(theme::BORDER)));
            }
            let stroke = |window: &mut Window, curve: &timeline::Curve, col: Hsla, w: f32| {
                let mut path = PathBuilder::stroke(px(w));
                let n = 96;
                for i in 0..=n {
                    let x = i as f32 / n as f32;
                    let p = point_px(b, CurvePoint::new(x, curve.eval(x)));
                    if i == 0 { path.move_to(p) } else { path.line_to(p) }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, col);
                }
            };
            // Diagonal reference, the other channels faintly, then this one.
            stroke(window, &timeline::Curve::default(), with_alpha(c(theme::TEXT_DIM), 0.35), 1.0);
            for (other, col) in &others {
                if !other.is_identity() {
                    stroke(window, other, with_alpha(c(*col), 0.35), 1.0);
                }
            }
            stroke(window, &curve, c(color), 2.0);
            for q in curve.points() {
                let p = point_px(b, q);
                let r = 4.5;
                let dot = Bounds::new(point(p.x - px(r), p.y - px(r)), size(px(2.0 * r), px(2.0 * r)));
                window.paint_quad(fill(dot, c(0xffffff)).corner_radii(px(r)).border_widths(px(1.0)).border_color(c(0x000000)));
            }
            window.paint_quad(outline(b, c(theme::BORDER), BorderStyle::Solid));
        },
    )
    .w_full()
    .h(px(CURVE_H));
    div()
        .flex()
        .flex_col()
        .child(tabs)
        .child(
            div()
                .id("curve-area")
                .cursor(CursorStyle::Crosshair)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| this.color_down(Hit::Curve, ev, cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.color_down(Hit::Curve, ev, cx)
                }))
                .child(area),
        )
        .child(div().text_xs().text_color(c(theme::TEXT_DIM)).mt_1().child("Click to add a point, drag to move, double-click to remove."))
}

/// Swatches (presets, custom ranges, "+"), then the selected range's
/// controls.
fn color_ranges(state: &AppState, value: &ColorCorrection, cx: &mut Context<AppState>) -> impl IntoElement {
    let sel = state.color.range;
    let swatch = |id: ElementId, hue: f32, selected: bool, changed: bool, tip: SharedString| {
        div()
            .id(id)
            .size(px(22.0))
            .rounded_full()
            .cursor_pointer()
            .bg(hue_color(hue))
            .border_2()
            .border_color(if selected { c(0xffffff) } else { c(theme::PANEL) })
            .flex()
            .items_center()
            .justify_center()
            .when(changed, |d| d.child(div().size(px(6.0)).rounded_full().bg(c(0x000000))))
            .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into())
    };
    let mut row = div().flex().flex_row().flex_wrap().gap_1().items_center();
    for p in ColorPreset::ALL {
        let changed = value.preset(p).is_some_and(|r| !r.is_zero());
        row = row.child(swatch(SharedString::from(format!("range-{p:?}")).into(), p.hue(), sel == RangeSel::Preset(p), changed, p.name().into()).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.color.range = RangeSel::Preset(p);
                cx.notify();
            }),
        ));
    }
    for (i, r) in value.colors.iter().enumerate() {
        let ColorTarget::Custom { hue, .. } = r.target else { continue };
        row = row.child(
            swatch(("range-custom", i).into(), hue, sel == RangeSel::Custom(i), !r.is_zero(), format!("Custom {}", hue_hex(hue)).into())
                .rounded_sm()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.color.range = RangeSel::Custom(i);
                        cx.notify();
                    }),
                ),
        );
    }
    row = row.child(
        button("range-add", "+ Custom", false)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.add_custom_range(cx))),
    );

    let title = match sel {
        RangeSel::Preset(p) => format!("{} ({:.0}° ± 60°)", p.name(), p.hue()),
        RangeSel::Custom(i) => {
            let t = value.colors.get(i).map(|r| r.target).unwrap_or(ColorTarget::Custom { hue: 0.0, width: 60.0 });
            format!("Custom {} ({:.0}° ± {:.0}°)", hue_hex(t.center()), t.center(), t.width() / 2.0)
        }
    };
    let mut col = div().flex().flex_col().gap_1().child(row).child(div().mt_1().text_xs().text_color(c(theme::TEXT_DIM)).child(title));

    if let RangeSel::Custom(i) = sel {
        let target = value.colors.get(i).map(|r| r.target).unwrap_or(ColorTarget::Custom { hue: 0.0, width: 60.0 });
        col = col.child(hue_strip(target.center(), target.width(), cx));
        let editing = state.color.hex.clone();
        let shown = editing.clone().unwrap_or_else(|| hue_hex(target.center()));
        let hex_field = div()
            .id("range-hex")
            .key_context("ColorHex")
            .track_focus(&state.color_hex_focus)
            .on_key_down(cx.listener(AppState::on_hex_key))
            .w(px(84.0))
            .h(px(22.0))
            .px_2()
            .flex()
            .items_center()
            .rounded_sm()
            .bg(c(theme::BG))
            .border_1()
            .border_color(if editing.is_some() { c(theme::ACCENT) } else { c(theme::BORDER) })
            .font_family("Menlo")
            .text_xs()
            .cursor(CursorStyle::IBeam)
            .child(shown)
            .when(editing.is_some(), |d| d.child(div().w(px(1.5)).h(px(13.0)).ml(px(1.0)).bg(c(theme::ACCENT))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.color.hex = Some("#".into());
                    window.focus(&this.color_hex_focus);
                    cx.notify();
                }),
            );
        col = col.child(
            div()
                .flex()
                .flex_row()
                .gap_1()
                .items_center()
                .child(div().size(px(22.0)).rounded_sm().bg(hue_color(target.center())))
                .child(hex_field)
                .child(
                    button("range-pick", "Pick from viewer", state.color.picking)
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.toggle_picking(cx))),
                )
                .child(
                    button("range-remove", "Remove", false)
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| this.remove_custom_range(i, cx))),
                ),
        );
        col = col.child(slider(Knob::RangeWidth, Knob::RangeWidth.get(value, sel), cx));
    } else {
        col = col.child(
            div().flex().flex_row().child(
                button("range-pick", "Pick a custom colour from the viewer", state.color.picking)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.toggle_picking(cx))),
            ),
        );
    }
    for k in [Knob::RangeHue, Knob::RangeSaturation, Knob::RangeLightness] {
        col = col.child(slider(k, k.get(value, sel), cx));
    }
    col
}

/// A rainbow strip with the custom range's centre and extent marked; click
/// or drag to move the centre.
fn hue_strip(center: f32, width: f32, cx: &mut Context<AppState>) -> impl IntoElement {
    let entity = cx.entity();
    let area = canvas(
        move |bounds, _, cx| {
            entity.update(cx, |s, _| {
                s.color.bounds.insert(Hit::HueStrip, bounds);
            })
        },
        move |b, _, window, _| {
            let w = f32::from(b.size.width);
            let n = 72;
            for i in 0..n {
                let x0 = w * i as f32 / n as f32;
                let x1 = w * (i + 1) as f32 / n as f32 + 0.5;
                let cell = Bounds::new(point(b.origin.x + px(x0), b.origin.y), size(px(x1 - x0), b.size.height));
                window.paint_quad(fill(cell, hue_color(360.0 * (i as f32 + 0.5) / n as f32)));
            }
            // Dim what the range doesn't select (it may wrap around 0°/360°).
            let half = width / 2.0;
            let dim = |window: &mut Window, h0: f32, h1: f32| {
                if h1 > h0 {
                    let cell = Bounds::new(point(b.origin.x + px(w * h0 / 360.0), b.origin.y), size(px(w * (h1 - h0) / 360.0), b.size.height));
                    window.paint_quad(fill(cell, with_alpha(c(0x000000), 0.6)));
                }
            };
            let (lo, hi) = (center - half, center + half);
            if lo < 0.0 {
                dim(window, hi, lo + 360.0);
            } else if hi > 360.0 {
                dim(window, hi - 360.0, lo);
            } else {
                dim(window, 0.0, lo);
                dim(window, hi, 360.0);
            }
            let x = b.origin.x + px(w * center / 360.0);
            window.paint_quad(fill(Bounds::new(point(x - px(1.5), b.origin.y - px(2.0)), size(px(3.0), b.size.height + px(4.0))), c(0xffffff)));
            window.paint_quad(outline(b, c(theme::BORDER), BorderStyle::Solid));
        },
    )
    .w_full()
    .h(px(16.0));
    div()
        .id("hue-strip")
        .py_1()
        .cursor(CursorStyle::ResizeLeftRight)
        .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| this.color_down(Hit::HueStrip, ev, cx)))
        .child(area)
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(c(theme::PANEL_2))
            .border_1()
            .border_color(c(theme::BORDER))
            .text_xs()
            .text_color(c(theme::TEXT))
            .child(self.0.clone())
    }
}
