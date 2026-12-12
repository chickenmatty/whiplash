//! The timeline: track headers (divs) and one custom-painted canvas for the
//! ruler, clip lanes, gaps, thumbnails, waveforms, drag ghosts, snap line
//! and playhead.
//!
//! The canvas scene is built in its prepaint phase (where the real bounds
//! are known) by `AppState::build_scene`, then painted. Everything outside
//! the visible region is culled. Mouse → time conversion always yields
//! whole frames (`seconds_to_frame_round`).

use std::sync::Arc;

use gpui::prelude::*;
use gpui::*;
use timeline::{Clip, ClipId, ClipKind, Command, Frame, FrameRate, Gap, Outcome, TrackId};

use crate::context_menu::{MenuAction, MenuItem};
use crate::images::KEEP_THUMB;
use crate::ruler::{self, LADDER, Step};
use crate::state::AppState;
use crate::theme::{self, c, ca, with_alpha};

// ----------------------------------------------------------------------
// Interaction state
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DragMode {
    Move,
    TrimStart,
    TrimEnd,
}

#[derive(Clone, Debug)]
pub struct ClipDrag {
    pub clip: ClipId,
    pub mode: DragMode,
    pub orig: Clip,
    pub orig_track: usize,
    pub down: Point<Pixels>,
    /// Seconds between the grabbed point and the edge being dragged.
    pub grab_s: f64,
    /// Passed the movement threshold.
    pub active: bool,
    pub target_track: usize,
    pub start: Frame,
    pub end: Frame,
    pub snap: Option<Frame>,
    pub valid: bool,
    /// Alt is held during a move: dropping places a copy and leaves the
    /// original where it is.
    pub duplicate: bool,
}

/// Rubber-band selection started on empty track space or a gap. Corners are
/// stored in content coordinates (seconds, pixels from the top of track 0)
/// so the box stays anchored while the view scrolls.
#[derive(Clone, Debug)]
pub struct Marquee {
    pub down: Point<Pixels>,
    pub anchor_s: f64,
    pub anchor_y: f32,
    pub cur_s: f64,
    pub cur_y: f32,
    /// Passed the movement threshold (otherwise it's a plain click).
    pub active: bool,
    /// Selection when the drag began (kept when Shift is held).
    pub base: Vec<ClipId>,
    pub additive: bool,
    /// Gap under the press: a click without dragging closes it.
    pub gap: Option<(usize, Gap)>,
}

#[derive(Clone, Debug)]
pub enum Drag {
    None,
    Scrub,
    Clip(ClipDrag),
    Marquee(Marquee),
    Track(TrackDrag),
}

/// Reordering a track by dragging its header.
#[derive(Clone, Debug)]
pub struct TrackDrag {
    pub track: TrackId,
    /// Index of the track when the drag started.
    pub from: usize,
    pub down: Point<Pixels>,
    /// Becomes true after a few pixels of movement (a plain click only selects).
    pub active: bool,
    /// Insertion slot: 0 = above the first track, `n` = below the last.
    pub slot: usize,
}

/// Final index for `Command::MoveTrack` when a track at `from` is dropped
/// into insertion slot `slot` (0..=n). `None` if it wouldn't move.
pub fn track_drop_index(from: usize, slot: usize) -> Option<usize> {
    let to = if slot > from { slot - 1 } else { slot };
    (to != from).then_some(to)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zone {
    Body,
    LeftEdge,
    RightEdge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hover {
    None,
    Ruler,
    Clip { clip: ClipId, zone: Zone },
    Gap { track: usize, gap: Gap },
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Ruler,
    Clip {
        track: usize,
        clip: ClipId,
        zone: Zone,
    },
    Gap {
        track: usize,
        gap: Gap,
    },
    Empty {
        track: usize,
    },
    BelowTracks,
    Outside,
}

// ----------------------------------------------------------------------
// Geometry
// ----------------------------------------------------------------------

/// Maps between window pixels and timeline frames for the canvas.
#[derive(Clone, Copy, Debug)]
pub struct Geo {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub pps: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub fr: FrameRate,
}

impl Geo {
    pub fn right(&self) -> f32 {
        self.left + self.width
    }
    pub fn bottom(&self) -> f32 {
        self.top + self.height
    }
    pub fn lanes_top(&self) -> f32 {
        self.top + theme::RULER_H
    }
    pub fn x_of_secs(&self, s: f64) -> f32 {
        self.left + (s * self.pps - self.scroll_x) as f32
    }
    pub fn x_of_frame(&self, f: Frame) -> f32 {
        self.x_of_secs(self.fr.frame_to_seconds(f))
    }
    pub fn secs_at(&self, x: f32) -> f64 {
        ((x - self.left) as f64 + self.scroll_x) / self.pps
    }
    /// Nearest frame boundary to `x` (snapping).
    pub fn frame_round(&self, x: f32) -> Frame {
        self.fr.seconds_to_frame_round(self.secs_at(x))
    }
    /// Frame cell containing `x`.
    pub fn frame_floor(&self, x: f32) -> Frame {
        self.fr.seconds_to_frame_floor(self.secs_at(x))
    }
    pub fn px_per_frame(&self) -> f64 {
        self.pps / self.fr.as_f64()
    }
    pub fn track_top(&self, i: usize) -> f32 {
        self.lanes_top() + i as f32 * theme::TRACK_H - self.scroll_y as f32
    }
    /// Track row under `y` (may be >= track count).
    pub fn row_at(&self, y: f32) -> Option<usize> {
        if y < self.lanes_top() {
            return None;
        }
        Some(
            ((y - self.lanes_top() + self.scroll_y as f32) / theme::TRACK_H)
                .floor()
                .max(0.0) as usize,
        )
    }
    /// Window `y` → content y (pixels from the top of track 0).
    pub fn content_y(&self, y: f32) -> f32 {
        y - self.lanes_top() + self.scroll_y as f32
    }
    /// Content y → window `y`.
    pub fn window_y(&self, cy: f32) -> f32 {
        cy + self.lanes_top() - self.scroll_y as f32
    }
    pub fn lanes_bounds(&self) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.left), px(self.lanes_top())),
            size(px(self.width), px(self.bottom() - self.lanes_top())),
        )
    }
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Bounds<Pixels> {
    Bounds::new(
        point(px(x0), px(y0)),
        size(px((x1 - x0).max(0.0)), px((y1 - y0).max(0.0))),
    )
}

// ----------------------------------------------------------------------
// Scene (display list built in prepaint, painted in paint)
// ----------------------------------------------------------------------

pub enum Prim {
    Quad {
        b: Bounds<Pixels>,
        bg: Hsla,
        radius: f32,
        border: Option<(Hsla, f32)>,
    },
    Text {
        origin: Point<Pixels>,
        text: SharedString,
        size: f32,
        color: Hsla,
    },
    Image {
        b: Bounds<Pixels>,
        img: Arc<RenderImage>,
    },
    Lines {
        segs: Vec<(Point<Pixels>, Point<Pixels>)>,
        color: Hsla,
        width: f32,
    },
}

#[derive(Default)]
pub struct Scene {
    prims: Vec<(Prim, Option<Bounds<Pixels>>)>,
    mask: Option<Bounds<Pixels>>,
}

impl Scene {
    fn push(&mut self, p: Prim) {
        self.prims.push((p, self.mask));
    }
    fn quad(&mut self, b: Bounds<Pixels>, bg: Hsla) {
        self.push(Prim::Quad {
            b,
            bg,
            radius: 0.0,
            border: None,
        });
    }
    fn rquad(&mut self, b: Bounds<Pixels>, bg: Hsla, radius: f32, border: Option<(Hsla, f32)>) {
        self.push(Prim::Quad {
            b,
            bg,
            radius,
            border,
        });
    }
    fn text(&mut self, x: f32, y: f32, text: impl Into<SharedString>, size: f32, color: Hsla) {
        self.push(Prim::Text {
            origin: point(px(x), px(y)),
            text: text.into(),
            size,
            color,
        });
    }
    fn vline(&mut self, x: f32, y0: f32, y1: f32, color: Hsla, w: f32) {
        self.quad(rect(x - w / 2.0, y0, x + w / 2.0, y1), color);
    }
    fn set_mask(&mut self, mask: Option<Bounds<Pixels>>) {
        self.mask = mask;
    }

    pub fn paint(self, window: &mut Window, cx: &mut App) {
        let font = window.text_style().font();
        for (prim, mask) in self.prims {
            let draw = |window: &mut Window, cx: &mut App| match prim {
                Prim::Quad {
                    b,
                    bg,
                    radius,
                    border,
                } => {
                    let (bc, bw) = border.unwrap_or((transparent_black(), 0.0));
                    window.paint_quad(quad(b, px(radius), bg, px(bw), bc, BorderStyle::Solid));
                }
                Prim::Text {
                    origin,
                    text,
                    size,
                    color,
                } => {
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let line = window
                        .text_system()
                        .shape_line(text, px(size), &[run], None);
                    let _ = line.paint(origin, px(size * 1.3), window, cx);
                }
                Prim::Image { b, img } => {
                    let _ = window.paint_image(b, Corners::default(), img, 0, false);
                }
                Prim::Lines { segs, color, width } => {
                    let mut pb = PathBuilder::stroke(px(width));
                    for (a, b) in segs {
                        pb.move_to(a);
                        pb.line_to(b);
                    }
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, color);
                    }
                }
            };
            match mask {
                Some(m) => {
                    window.with_content_mask(Some(ContentMask { bounds: m }), |w| draw(w, cx))
                }
                None => draw(window, cx),
            }
        }
    }
}

fn clip_color(clip: &Clip) -> u32 {
    match clip.kind {
        ClipKind::Video if clip.linked_audio => theme::CLIP_VIDEO_LINKED,
        ClipKind::Video => theme::CLIP_VIDEO,
        ClipKind::Audio => theme::CLIP_AUDIO,
        ClipKind::Image => theme::CLIP_IMAGE,
        ClipKind::Adjustment => theme::CLIP_ADJUSTMENT,
    }
}

// ----------------------------------------------------------------------
// AppState: geometry, hit testing, scene building, events
// ----------------------------------------------------------------------

impl AppState {
    pub fn geo(&self) -> Geo {
        let b = self.tl_bounds;
        Geo {
            left: f32::from(b.origin.x),
            top: f32::from(b.origin.y),
            width: f32::from(b.size.width).max(1.0),
            height: f32::from(b.size.height).max(1.0),
            pps: self.pps,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            fr: self.timeline().frame_rate,
        }
    }

    pub fn hit_test(&self, pos: Point<Pixels>) -> Hit {
        let g = self.geo();
        let (x, y) = (f32::from(pos.x), f32::from(pos.y));
        if x < g.left || x > g.right() || y < g.top || y > g.bottom() {
            return Hit::Outside;
        }
        if y < g.lanes_top() {
            return Hit::Ruler;
        }
        let tl = self.timeline();
        let Some(row) = g.row_at(y) else {
            return Hit::Outside;
        };
        let Some(track) = tl.tracks.get(row) else {
            return Hit::BelowTracks;
        };
        for clip in &track.clips {
            let x0 = g.x_of_frame(clip.start);
            let x1 = g.x_of_frame(clip.end());
            if x >= x0 && x <= x1 {
                let edge = theme::EDGE_PX.min((x1 - x0) / 3.0);
                let zone = if x - x0 <= edge {
                    Zone::LeftEdge
                } else if x1 - x <= edge {
                    Zone::RightEdge
                } else {
                    Zone::Body
                };
                return Hit::Clip {
                    track: row,
                    clip: clip.id,
                    zone,
                };
            }
        }
        let frame = g.frame_floor(x);
        if let Ok(Some(gap)) = tl.gap_at(track.id, frame) {
            return Hit::Gap { track: row, gap };
        }
        Hit::Empty { track: row }
    }

    fn hover_for(&self, hit: Hit) -> Hover {
        match hit {
            Hit::Ruler => Hover::Ruler,
            Hit::Clip { clip, zone, .. } => Hover::Clip { clip, zone },
            Hit::Gap { track, gap } => Hover::Gap { track, gap },
            Hit::Empty { .. } | Hit::BelowTracks => Hover::Empty,
            Hit::Outside => Hover::None,
        }
    }

    pub fn cursor_style(&self) -> CursorStyle {
        match &self.drag {
            Drag::Scrub => return CursorStyle::ResizeLeftRight,
            Drag::Track(d) if d.active => return CursorStyle::ClosedHand,
            Drag::Clip(d) if d.active => {
                return match d.mode {
                    DragMode::Move if d.duplicate => CursorStyle::DragCopy,
                    DragMode::Move => CursorStyle::ClosedHand,
                    _ => CursorStyle::ResizeLeftRight,
                };
            }
            _ => {}
        }
        match self.hover {
            Hover::Clip {
                zone: Zone::LeftEdge | Zone::RightEdge,
                ..
            } => CursorStyle::ResizeLeftRight,
            Hover::Clip { .. } => CursorStyle::OpenHand,
            Hover::Gap { .. } => CursorStyle::PointingHand,
            Hover::Ruler => CursorStyle::PointingHand,
            _ => CursorStyle::Arrow,
        }
    }

    // ---------------- events ----------------

    pub fn on_timeline_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        self.context_menu = None;
        let hit = self.hit_test(ev.position);
        let g = self.geo();
        match hit {
            Hit::Ruler => {
                self.pause(cx);
                self.drag = Drag::Scrub;
                let f = g.frame_round(f32::from(ev.position.x)).max(0);
                self.seek(f, cx);
            }
            Hit::Clip { track, clip, zone } => {
                let tl = self.timeline();
                let track_id = tl.tracks[track].id;
                let Ok(c) = tl.clip(clip).cloned() else {
                    return;
                };
                self.selected_gap = None;
                if ev.modifiers.shift {
                    if let Some(i) = self.selected_clips.iter().position(|x| *x == clip) {
                        self.selected_clips.remove(i);
                    } else {
                        self.selected_clips.push(clip);
                    }
                } else if !self.selected_clips.contains(&clip) || self.selected_clips.len() > 1 {
                    self.selected_clips = vec![clip];
                }
                self.selected_track = Some(track_id);
                let mode = match zone {
                    Zone::Body => DragMode::Move,
                    Zone::LeftEdge => DragMode::TrimStart,
                    Zone::RightEdge => DragMode::TrimEnd,
                };
                let mouse_s = g.secs_at(f32::from(ev.position.x));
                let edge_s = match mode {
                    DragMode::TrimEnd => g.fr.frame_to_seconds(c.end()),
                    _ => g.fr.frame_to_seconds(c.start),
                };
                self.drag = Drag::Clip(ClipDrag {
                    clip,
                    mode,
                    orig_track: track,
                    down: ev.position,
                    grab_s: mouse_s - edge_s,
                    active: false,
                    target_track: track,
                    start: c.start,
                    end: c.end(),
                    snap: None,
                    valid: true,
                    duplicate: mode == DragMode::Move && ev.modifiers.alt,
                    orig: c,
                });
            }
            Hit::Gap { track, .. } | Hit::Empty { track } => {
                self.selected_track = Some(self.timeline().tracks[track].id);
                let gap = match hit {
                    Hit::Gap { track, gap } => Some((track, gap)),
                    _ => None,
                };
                self.begin_marquee(ev, gap);
            }
            Hit::BelowTracks => self.begin_marquee(ev, None),
            Hit::Outside => {}
        }
        cx.notify();
    }

    fn begin_marquee(&mut self, ev: &MouseDownEvent, gap: Option<(usize, Gap)>) {
        let g = self.geo();
        let additive = ev.modifiers.shift;
        self.selected_gap = None;
        if !additive {
            self.selected_clips.clear();
        }
        let s = g.secs_at(f32::from(ev.position.x));
        let y = g.content_y(f32::from(ev.position.y));
        self.drag = Drag::Marquee(Marquee {
            down: ev.position,
            anchor_s: s,
            anchor_y: y,
            cur_s: s,
            cur_y: y,
            active: false,
            base: self.selected_clips.clone(),
            additive,
            gap,
        });
    }

    /// Clips intersecting the marquee rectangle, top track first.
    fn clips_in_marquee(&self, m: &Marquee) -> Vec<ClipId> {
        let (s0, s1) = (m.anchor_s.min(m.cur_s), m.anchor_s.max(m.cur_s));
        let (y0, y1) = (m.anchor_y.min(m.cur_y), m.anchor_y.max(m.cur_y));
        let tl = self.timeline();
        let fr = tl.frame_rate;
        let mut out = Vec::new();
        for (i, t) in tl.tracks.iter().enumerate() {
            let (ty0, ty1) = (i as f32 * theme::TRACK_H, (i + 1) as f32 * theme::TRACK_H);
            if ty1 <= y0 || ty0 >= y1 {
                continue;
            }
            for c in &t.clips {
                let (cs, ce) = (fr.frame_to_seconds(c.start), fr.frame_to_seconds(c.end()));
                if cs < s1 && ce > s0 {
                    out.push(c.id);
                }
            }
        }
        out
    }

    fn update_marquee_selection(&mut self, m: &Marquee) {
        let hits = self.clips_in_marquee(m);
        let mut sel = if m.additive { m.base.clone() } else { Vec::new() };
        for id in hits {
            if !sel.contains(&id) {
                sel.push(id);
            }
        }
        self.selected_clips = sel;
    }

    pub fn on_timeline_right_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        self.drag = Drag::None;
        let hit = self.hit_test(ev.position);
        let items = match hit {
            Hit::Clip { track, clip, .. } => {
                let tl = self.timeline();
                let Ok(c) = tl.clip(clip) else { return };
                let can_separate = c.kind == ClipKind::Video && c.linked_audio;
                let can_grade = c.can_grade();
                let can_split = self.playhead > c.start && self.playhead < c.end();
                let track_id = tl.tracks[track].id;
                if !self.selected_clips.contains(&clip) {
                    self.selected_clips = vec![clip];
                }
                self.selected_track = Some(track_id);
                vec![
                    MenuItem::new(
                        "Separate Audio",
                        can_separate,
                        MenuAction::SeparateAudio(clip),
                    ),
                    MenuItem::new(
                        "Split at Playhead",
                        can_split,
                        MenuAction::SplitAtPlayhead(clip),
                    ),
                    MenuItem::new("Color…", can_grade, MenuAction::ColorClip(clip)),
                    MenuItem::new("Add Adjustment Layer Above", true, MenuAction::AddAdjustmentLayer),
                    MenuItem::new("Delete Clip", true, MenuAction::DeleteClip(clip)),
                ]
            }
            Hit::Gap { track, gap } => {
                let id = self.timeline().tracks[track].id;
                self.selected_track = Some(id);
                self.selected_clips.clear();
                self.selected_gap = Some(gap);
                vec![
                    MenuItem::new("Delete Gap", true, MenuAction::DeleteGap(gap)),
                    MenuItem::new("Delete All Gaps", true, MenuAction::DeleteAllGaps),
                    MenuItem::new(
                        "Delete All Gaps in This Track",
                        true,
                        MenuAction::DeleteAllGapsInTrack(id),
                    ),
                ]
            }
            Hit::Empty { track } => {
                let id = self.timeline().tracks[track].id;
                self.selected_track = Some(id);
                self.track_menu_items(Some(track))
            }
            Hit::BelowTracks => vec![MenuItem::new("Add Track", true, MenuAction::AddTrack(None))],
            Hit::Ruler | Hit::Outside => return,
        };
        self.open_context_menu(ev.position, items, cx);
    }

    pub fn track_menu_items(&self, track: Option<usize>) -> Vec<MenuItem> {
        let id = track
            .and_then(|i| self.timeline().tracks.get(i))
            .map(|t| t.id);
        let mut items = vec![MenuItem::new(
            "Add Track",
            true,
            MenuAction::AddTrack(track.map(|i| i + 1)),
        )];
        match id {
            Some(id) => items.push(MenuItem::new(
                "Delete Track",
                true,
                MenuAction::DeleteTrack(id),
            )),
            None => items.push(MenuItem::new(
                "Delete Track",
                false,
                MenuAction::AddTrack(None),
            )),
        }
        items
    }

    pub fn on_timeline_hover(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.drag, Drag::None) {
            return;
        }
        let hover = self.hover_for(self.hit_test(ev.position));
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    /// Global mouse-move while dragging (registered from the canvas paint so
    /// it keeps working outside the timeline).
    pub fn on_drag_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if matches!(self.drag, Drag::None) {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            // Missed the mouse-up (e.g. released outside the window).
            self.drag = Drag::None;
            cx.notify();
            return;
        }
        let g = self.geo();
        let x = f32::from(ev.position.x);
        match &self.drag {
            Drag::Track(d) => {
                let mut d = d.clone();
                if !d.active {
                    if f32::from((ev.position.y - d.down.y).abs()) < 4.0 {
                        return;
                    }
                    d.active = true;
                }
                let n = self.timeline().tracks.len();
                let cy = g.content_y(f32::from(ev.position.y));
                d.slot = ((cy / theme::TRACK_H).round().max(0.0) as usize).min(n);
                self.drag = Drag::Track(d);
                cx.notify();
            }
            Drag::Scrub => {
                let f = g.frame_round(x).max(0);
                if f != self.playhead {
                    self.seek(f, cx);
                }
                self.edge_autoscroll(x);
            }
            Drag::Clip(d) => {
                let mut d = d.clone();
                if !d.active {
                    let dist = (ev.position.x - d.down.x)
                        .abs()
                        .max((ev.position.y - d.down.y).abs());
                    if f32::from(dist) < 3.0 {
                        return;
                    }
                    d.active = true;
                }
                d.duplicate = d.mode == DragMode::Move && ev.modifiers.alt;
                self.update_clip_drag(&mut d, ev.position, !ev.modifiers.platform);
                self.drag = Drag::Clip(d);
                self.edge_autoscroll(x);
                cx.notify();
            }
            Drag::Marquee(m) => {
                let mut m = m.clone();
                if !m.active {
                    let dist = (ev.position.x - m.down.x)
                        .abs()
                        .max((ev.position.y - m.down.y).abs());
                    if f32::from(dist) < 3.0 {
                        return;
                    }
                    m.active = true;
                }
                self.edge_autoscroll(x);
                let g = self.geo();
                m.cur_s = g.secs_at(x).max(0.0);
                m.cur_y = g.content_y(f32::from(ev.position.y)).max(0.0);
                self.update_marquee_selection(&m);
                self.drag = Drag::Marquee(m);
                cx.notify();
            }
            Drag::None => {}
        }
    }

    /// Scroll the view when dragging near the left/right edge.
    fn edge_autoscroll(&mut self, x: f32) {
        let g = self.geo();
        let margin = 24.0;
        if x > g.right() - margin {
            self.scroll_x += ((x - (g.right() - margin)) * 0.5) as f64;
        } else if x < g.left + margin && self.scroll_x > 0.0 {
            self.scroll_x = (self.scroll_x - ((g.left + margin - x) * 0.5) as f64).max(0.0);
        }
    }

    fn update_clip_drag(&mut self, d: &mut ClipDrag, pos: Point<Pixels>, magnet: bool) {
        let g = self.geo();
        let tl = self.timeline();
        let fr = g.fr;
        let x = f32::from(pos.x);
        let edge = fr.seconds_to_frame_round(g.secs_at(x) - d.grab_s);
        // A copy can snap to the original it was dragged from.
        let mut points = if magnet {
            tl.snap_points((!d.duplicate).then_some(d.clip))
        } else {
            Vec::new()
        };
        if magnet {
            points.push(self.playhead);
        }
        // Nearest snap point to any of the candidate edges (within SNAP_PX).
        let snap_to = |edges: &[Frame]| -> Option<(Frame, Frame)> {
            let mut best: Option<(f32, Frame, Frame)> = None;
            for &e in edges {
                let ex = g.x_of_frame(e);
                for &p in &points {
                    let dist = (g.x_of_frame(p) - ex).abs();
                    if dist <= theme::SNAP_PX && best.is_none_or(|b| dist < b.0) {
                        best = Some((dist, e, p));
                    }
                }
            }
            best.map(|(_, e, p)| (e, p))
        };
        let orig = &d.orig;
        let track_count = tl.tracks.len().max(1);
        d.snap = None;
        match d.mode {
            DragMode::Move => {
                let dur = orig.duration;
                let mut start = edge.max(0);
                if let Some((e, p)) = snap_to(&[start, start + dur]) {
                    start = (start + (p - e)).max(0);
                    d.snap = Some(p);
                }
                d.start = start;
                d.end = start + dur;
                let row = g.row_at(f32::from(pos.y)).unwrap_or(0);
                d.target_track = row.min(track_count - 1);
            }
            DragMode::TrimStart => {
                let track = &tl.tracks[d.orig_track];
                let prev_end = track
                    .clips
                    .iter()
                    .filter(|c| c.end() <= orig.start && c.id != orig.id)
                    .map(|c| c.end())
                    .max()
                    .unwrap_or(0);
                let src_lo = if orig.kind.is_timeless() {
                    0
                } else {
                    orig.start - orig.source_in
                };
                let lo = prev_end.max(src_lo).max(0);
                let hi = orig.end() - 1;
                let mut s = edge;
                if let Some((_, p)) = snap_to(&[s]) {
                    s = p;
                    d.snap = Some(p);
                }
                s = s.clamp(lo, hi);
                if d.snap != Some(s) {
                    d.snap = None;
                }
                d.start = s;
                d.end = orig.end();
                d.target_track = d.orig_track;
            }
            DragMode::TrimEnd => {
                let track = &tl.tracks[d.orig_track];
                let next_start = track
                    .clips
                    .iter()
                    .filter(|c| c.start >= orig.end() && c.id != orig.id)
                    .map(|c| c.start)
                    .min();
                let src_hi = tl
                    .media_frames(orig.media)
                    .ok()
                    .flatten()
                    .map(|avail| orig.start - orig.source_in + avail);
                let hi = match (next_start, src_hi) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => Frame::MAX / 4,
                };
                let lo = orig.start + 1;
                let mut e = edge;
                if let Some((_, p)) = snap_to(&[e]) {
                    e = p;
                    d.snap = Some(p);
                }
                e = e.clamp(lo, hi.max(lo));
                if d.snap != Some(e) {
                    d.snap = None;
                }
                d.start = orig.start;
                d.end = e;
                d.target_track = d.orig_track;
            }
        }
        let track_id = tl.tracks.get(d.target_track).map(|t| t.id);
        let ignore = (!d.duplicate).then_some(d.clip);
        d.valid = d.start >= 0
            && track_id.is_some_and(|t| {
                tl.is_range_free(t, d.start, d.end, ignore)
                    .unwrap_or(false)
            });
    }

    pub fn on_drag_end(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        match drag {
            Drag::None => return,
            Drag::Scrub => {}
            Drag::Track(d) => {
                if d.active
                    && let Some(index) = track_drop_index(d.from, d.slot)
                    && self.apply(Command::MoveTrack { track: d.track, index }, cx).is_ok()
                {
                    let name = self.timeline().track(d.track).map(|t| t.name.clone()).unwrap_or_default();
                    self.info(format!("Moved {name} to position {}", index + 1), cx);
                }
            }
            Drag::Marquee(m) => {
                if m.active {
                    let n = self.selected_clips.len();
                    if n > 0 {
                        self.info(format!("Selected {n} clip{}", if n == 1 { "" } else { "s" }), cx);
                    }
                } else if let Some((_, gap)) = m.gap {
                    // Plain click on a gap selects it; Delete or the context
                    // menu closes it.
                    self.selected_clips.clear();
                    self.selected_gap = Some(gap);
                    let fr = self.timeline().frame_rate;
                    self.info(
                        format!(
                            "Gap of {} frames ({:.2}s) selected · Delete to close it",
                            gap.len(),
                            fr.frame_to_seconds(gap.len())
                        ),
                        cx,
                    );
                }
            }
            Drag::Clip(mut d) => {
                // Alt may have been pressed or released after the last move.
                if d.mode == DragMode::Move {
                    d.duplicate = ev.modifiers.alt;
                }
                if d.active && d.duplicate {
                    let Some(track) = self.timeline().tracks.get(d.target_track).map(|t| t.id) else {
                        return;
                    };
                    // Dropping a copy onto its original fails like any overlap.
                    if let Ok(Outcome::Clip { clip }) =
                        self.apply(Command::DuplicateClip { clip: d.clip, track, start: d.start }, cx)
                    {
                        self.selected_clips = vec![clip];
                        self.selected_track = Some(track);
                        self.info(format!("Duplicated {}", d.orig.name), cx);
                    }
                } else if d.active {
                    let tl = self.timeline();
                    let Some(track) = tl.tracks.get(d.target_track).map(|t| t.id) else {
                        return;
                    };
                    let cmd = match d.mode {
                        DragMode::Move => {
                            if d.start == d.orig.start && d.target_track == d.orig_track {
                                None
                            } else {
                                Some(Command::MoveClip {
                                    clip: d.clip,
                                    track,
                                    start: d.start,
                                })
                            }
                        }
                        DragMode::TrimStart => {
                            (d.start != d.orig.start).then_some(Command::TrimStart {
                                clip: d.clip,
                                start: d.start,
                            })
                        }
                        DragMode::TrimEnd => (d.end != d.orig.end()).then_some(Command::TrimEnd {
                            clip: d.clip,
                            end: d.end,
                        }),
                    };
                    if let Some(cmd) = cmd {
                        // On error (e.g. overlap) nothing changes: the clip
                        // snaps back and the status line shows why.
                        if self.apply(cmd, cx).is_ok() {
                            self.selected_track = Some(track);
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.drag, Drag::None) {
            self.drag = Drag::None;
            cx.notify();
        }
    }

    pub fn on_timeline_scroll(
        &mut self,
        ev: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let d = ev.delta.pixel_delta(px(24.0));
        let (dx, dy) = (f32::from(d.x) as f64, f32::from(d.y) as f64);
        let g = self.geo();
        if ev.modifiers.alt {
            let amount = if dy.abs() >= dx.abs() { dy } else { dx };
            let factor = (amount * 0.012).exp();
            let anchor = (f32::from(ev.position.x) - g.left).max(0.0) as f64;
            self.zoom_to(self.pps * factor, anchor);
        } else if ev.modifiers.shift {
            let amount = if dx.abs() > dy.abs() { dx } else { dy };
            self.scroll_x -= amount;
        } else {
            self.scroll_x -= dx;
            let tracks_h = self.timeline().tracks.len() as f64 * theme::TRACK_H as f64;
            if tracks_h > self.lanes_height() {
                self.scroll_y -= dy;
            } else if dx.abs() < 0.5 {
                // Nothing to scroll vertically: the wheel scrolls time.
                self.scroll_x -= dy;
            }
        }
        self.clamp_view();
        cx.notify();
    }

    // ---------------- scene ----------------

    pub fn build_scene(&mut self, bounds: Bounds<Pixels>) -> Scene {
        self.tl_bounds = bounds;
        let g = self.geo();
        let mut s = Scene::default();
        let canvas_bounds = bounds;
        let lanes = g.lanes_bounds();
        let ppf = g.px_per_frame();
        let n_tracks = self.timeline().tracks.len();

        // Lanes background.
        s.set_mask(Some(lanes));
        s.quad(lanes, c(theme::LANE_A));
        for i in 0..n_tracks {
            let y = g.track_top(i);
            if y > g.bottom() || y + theme::TRACK_H < g.lanes_top() {
                continue;
            }
            let t = &self.timeline().tracks[i];
            let bg = if Some(t.id) == self.selected_track {
                theme::LANE_SELECTED
            } else if i % 2 == 0 {
                theme::LANE_A
            } else {
                theme::LANE_B
            };
            s.quad(rect(g.left, y, g.right(), y + theme::TRACK_H), c(bg));
            s.quad(
                rect(
                    g.left,
                    y + theme::TRACK_H - 1.0,
                    g.right(),
                    y + theme::TRACK_H,
                ),
                c(theme::BORDER),
            );
        }
        // End of timeline marker.
        let end_x = g.x_of_frame(self.timeline().duration());
        if end_x >= g.left && end_x <= g.right() {
            s.quad(
                rect(end_x, g.lanes_top(), g.right(), g.bottom()),
                ca(0x00000030),
            );
        }
        // Frame grid at high zoom.
        if ppf >= 12.0 {
            let first = g.frame_floor(g.left).max(0);
            let last = g.frame_floor(g.right()) + 1;
            for f in first..=last {
                let x = g.x_of_frame(f);
                s.vline(x, g.lanes_top(), g.bottom(), ca(0xffffff0a), 1.0);
            }
        }

        // Gaps.
        let hovered_gap = match self.hover {
            Hover::Gap { track, gap } if matches!(self.drag, Drag::None) => Some((track, gap)),
            _ => None,
        };
        for i in 0..n_tracks {
            let y = g.track_top(i);
            if y > g.bottom() || y + theme::TRACK_H < g.lanes_top() {
                continue;
            }
            let id = self.timeline().tracks[i].id;
            for gap in self.timeline().gaps(id).unwrap_or_default() {
                let (x0, x1) = (g.x_of_frame(gap.start), g.x_of_frame(gap.end));
                if x1 < g.left || x0 > g.right() {
                    continue;
                }
                let b = rect(x0, y + 3.0, x1, y + theme::TRACK_H - 3.0);
                let hovered = hovered_gap.is_some_and(|(t, hg)| t == i && hg == gap);
                let selected = self.selected_gap == Some(gap);
                if selected || hovered {
                    let m = b.intersect(&lanes);
                    s.set_mask(Some(m));
                    if selected {
                        s.rquad(b, ca(0x4f8cff40), 3.0, Some((c(theme::SELECTED_OUTLINE), 2.0)));
                    } else {
                        s.rquad(b, ca(0x4f8cff2a), 3.0, Some((ca(0x4f8cffaa), 1.0)));
                    }
                    let mut segs = Vec::new();
                    let h = theme::TRACK_H - 6.0;
                    let mut hx = x0 - h;
                    while hx < x1 {
                        segs.push((
                            point(px(hx), px(y + theme::TRACK_H - 3.0)),
                            point(px(hx + h), px(y + 3.0)),
                        ));
                        hx += 10.0;
                    }
                    s.push(Prim::Lines {
                        segs,
                        color: if selected { ca(0x4f8cff88) } else { ca(0x4f8cff55) },
                        width: 1.0,
                    });
                    let hint = if selected { "Delete to close gap" } else { "Click to select gap" };
                    if x1 - x0 > 120.0 {
                        let cx_ = (x0.max(g.left) + x1.min(g.right())) / 2.0;
                        s.rquad(
                            rect(
                                cx_ - 56.0,
                                y + theme::TRACK_H / 2.0 - 9.0,
                                cx_ + 56.0,
                                y + theme::TRACK_H / 2.0 + 9.0,
                            ),
                            ca(0x101318dd),
                            4.0,
                            None,
                        );
                        s.text(
                            cx_ - 50.0,
                            y + theme::TRACK_H / 2.0 - 7.5,
                            hint,
                            10.5,
                            c(0xcfe0ff),
                        );
                    }
                    s.set_mask(Some(lanes));
                } else {
                    s.rquad(b, ca(0xffffff06), 3.0, Some((ca(0xffffff10), 1.0)));
                }
            }
        }

        // Clips.
        let active_drag = match &self.drag {
            Drag::Clip(d) if d.active => Some(d.clone()),
            _ => None,
        };
        for i in 0..n_tracks {
            let y = g.track_top(i);
            if y > g.bottom() || y + theme::TRACK_H < g.lanes_top() {
                continue;
            }
            let clips: Vec<Clip> = self.timeline().tracks[i]
                .clips
                .iter()
                .filter(|c| g.x_of_frame(c.end()) >= g.left && g.x_of_frame(c.start) <= g.right())
                .cloned()
                .collect();
            for clip in clips {
                let dragged = active_drag.as_ref().is_some_and(|d| d.clip == clip.id && !d.duplicate);
                self.paint_clip(&mut s, &g, &clip, y, dragged, lanes);
            }
        }

        // Marquee selection box.
        if let Drag::Marquee(m) = &self.drag
            && m.active
        {
            let (x0, x1) = (g.x_of_secs(m.anchor_s), g.x_of_secs(m.cur_s));
            let (y0, y1) = (g.window_y(m.anchor_y), g.window_y(m.cur_y));
            let b = rect(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
            s.set_mask(Some(lanes));
            s.rquad(b, with_alpha(c(theme::ACCENT), 0.14), 2.0, Some((with_alpha(c(theme::ACCENT), 0.85), 1.0)));
            s.set_mask(None);
        }

        // Track reorder: highlight the dragged track and show where it lands.
        if let Drag::Track(d) = &self.drag
            && d.active
        {
            s.set_mask(Some(lanes));
            let y = g.track_top(d.from);
            s.quad(rect(g.left, y, g.right(), y + theme::TRACK_H), with_alpha(c(theme::ACCENT), 0.12));
            if track_drop_index(d.from, d.slot).is_some() {
                let ly = g.track_top(d.slot);
                s.quad(rect(g.left, ly - 1.5, g.right(), ly + 1.5), c(theme::ACCENT));
            }
            s.set_mask(None);
        }

        // Drag ghost + snap line.
        if let Some(d) = &active_drag {
            let y = g.track_top(d.target_track);
            let (x0, x1) = (g.x_of_frame(d.start), g.x_of_frame(d.end));
            let b = rect(x0, y + 2.0, x1, y + theme::TRACK_H - 2.0);
            let (fillc, border) = if d.valid {
                (ca(0xffffff22), c(0xffffff))
            } else {
                (ca(0xff4d5e33), c(theme::ERROR))
            };
            s.set_mask(Some(lanes));
            s.rquad(b, fillc, 4.0, Some((border, 2.0)));
            s.set_mask(None);
            let fr = g.fr;
            let label = match d.mode {
                DragMode::Move if d.duplicate => format!("+ {}  ({}f)", fr.timecode(d.start), d.start),
                DragMode::Move => format!("{}  ({}f)", fr.timecode(d.start), d.start),
                DragMode::TrimStart => {
                    format!("in {}  dur {}f", fr.timecode(d.start), d.end - d.start)
                }
                DragMode::TrimEnd => {
                    format!("out {}  dur {}f", fr.timecode(d.end), d.end - d.start)
                }
            };
            let lx = match d.mode {
                DragMode::TrimEnd => x1 - 170.0,
                _ => x0,
            }
            .clamp(g.left + 2.0, g.right() - 172.0);
            let ly = (y - 20.0).max(g.lanes_top() + 1.0);
            s.rquad(
                rect(lx, ly, lx + 170.0, ly + 18.0),
                ca(0x0d0f13ee),
                4.0,
                Some((border, 1.0)),
            );
            s.text(lx + 6.0, ly + 2.5, label, 11.0, c(0xffffff));
            if let Some(p) = d.snap {
                let sx = g.x_of_frame(p);
                s.vline(sx, g.top, g.bottom(), with_alpha(c(theme::SNAP), 0.25), 5.0);
                s.vline(sx, g.top, g.bottom(), c(theme::SNAP), 1.5);
            }
        }

        // Ruler (on top of lanes).
        s.set_mask(Some(canvas_bounds));
        self.paint_ruler(&mut s, &g);

        // Playhead.
        let phx = g.x_of_frame(self.playhead);
        if phx >= g.left - 6.0 && phx <= g.right() + 6.0 {
            s.vline(phx, g.top + 8.0, g.bottom(), c(theme::PLAYHEAD), 1.5);
            s.rquad(
                rect(phx - 6.0, g.top + 2.0, phx + 6.0, g.top + 14.0),
                c(theme::PLAYHEAD),
                3.0,
                None,
            );
        }
        s.set_mask(None);
        s
    }

    fn paint_ruler(&self, s: &mut Scene, g: &Geo) {
        let fr = g.fr;
        let ppf = g.px_per_frame();
        let top = g.top;
        let bottom = g.lanes_top();
        s.quad(rect(g.left, top, g.right(), bottom), c(theme::RULER_BG));
        let t0 = g.secs_at(g.left).max(0.0);
        let t1 = g.secs_at(g.right());

        // Individual frame cells when frames are wide.
        if ppf >= 40.0 {
            let first = g.frame_floor(g.left).max(0);
            let last = g.frame_floor(g.right());
            for f in first..=last {
                let (x0, x1) = (g.x_of_frame(f), g.x_of_frame(f + 1));
                let shade = if f % 2 == 0 {
                    ca(0xffffff0c)
                } else {
                    ca(0xffffff04)
                };
                s.quad(rect(x0, top + 15.0, x1, bottom), shade);
                s.vline(x0, top + 15.0, bottom, ca(0xffffff1a), 1.0);
                let label = format!("{f}");
                s.text(x0 + 3.0, top + 16.0, label, 9.5, c(theme::TEXT_DIM));
            }
        }

        let major = ruler::major_step(g.pps, fr, 80.0);
        let step = LADDER[major];
        // Minor ticks.
        if let Some(minor) = ruler::minor_step(major, g.pps, fr, 8.0) {
            for x in tick_positions(LADDER[minor], g, t0, t1) {
                s.vline(x, bottom - 5.0, bottom, c(theme::RULER_TICK), 1.0);
            }
        }
        // Major ticks + labels.
        match step {
            Step::Frames(n) => {
                let first = (fr.seconds_to_frame_floor(t0) / n) * n;
                let mut f = first.max(0);
                while g.x_of_frame(f) <= g.right() + 1.0 {
                    let x = g.x_of_frame(f);
                    s.vline(x, top + 3.0, bottom, c(0x7d8494), 1.0);
                    s.text(
                        x + 4.0,
                        top + 2.0,
                        ruler::frame_label(f, fr),
                        10.5,
                        c(theme::TEXT),
                    );
                    f += n;
                }
            }
            Step::Secs(sec) => {
                let mut k = (t0 / sec).floor() as i64;
                loop {
                    let t = k as f64 * sec;
                    let x = g.x_of_secs(t);
                    if x > g.right() + 1.0 {
                        break;
                    }
                    if t >= 0.0 {
                        s.vline(x, top + 3.0, bottom, c(0x7d8494), 1.0);
                        s.text(
                            x + 4.0,
                            top + 2.0,
                            ruler::secs_label(t, sec, t1),
                            10.5,
                            c(theme::TEXT),
                        );
                    }
                    k += 1;
                }
            }
        }
        s.quad(
            rect(g.left, bottom - 1.0, g.right(), bottom),
            c(theme::BORDER),
        );
    }

    fn paint_clip(
        &mut self,
        s: &mut Scene,
        g: &Geo,
        clip: &Clip,
        y: f32,
        dragged: bool,
        lanes: Bounds<Pixels>,
    ) {
        let fr = g.fr;
        let (x0, x1) = (g.x_of_frame(clip.start), g.x_of_frame(clip.end()));
        let body = rect(x0, y + 2.0, x1, y + theme::TRACK_H - 2.0);
        let mask = body.intersect(&lanes);
        let selected = self.selected_clips.contains(&clip.id);
        let base = c(clip_color(clip));
        let alpha = if dragged { 0.35 } else { 1.0 };
        let Ok(media) = self.timeline().media(clip.media).cloned() else {
            return;
        };
        // Thumbnails come from the proxy when one exists; waveforms always
        // from the original (proxies have no audio).
        let pic_path = self.proxies.picture_path(&media);
        let on_proxy = self.proxies.in_use(&media).is_some();
        let path = media.info.path.clone();

        s.set_mask(Some(mask));
        s.rquad(body, with_alpha(base, 0.55 * alpha), 4.0, None);

        // Content regions.
        let content_top = y + 2.0 + theme::CLIP_LABEL_H;
        let content_bottom = y + theme::TRACK_H - 2.0;
        let (pic_bottom, audio_strip) = match clip.kind {
            ClipKind::Video if clip.linked_audio => {
                let sb = content_bottom - theme::LINKED_AUDIO_H;
                (sb, Some((sb, content_bottom)))
            }
            ClipKind::Video | ClipKind::Image | ClipKind::Adjustment => (content_bottom, None),
            ClipKind::Audio => (content_top, Some((content_top, content_bottom))),
        };
        // Adjustment layers: vertical bands and a caption instead of pictures.
        if clip.kind == ClipKind::Adjustment && !dragged {
            let area = rect(x0, content_top, x1, content_bottom).intersect(&mask);
            s.set_mask(Some(area));
            let mut x = x0.max(g.left - 12.0);
            let mut i = ((x - x0) / 12.0).floor() as i64;
            x = x0 + i as f32 * 12.0;
            while x < x1.min(g.right()) {
                if i % 2 == 0 {
                    s.quad(rect(x, content_top, x + 6.0, content_bottom), with_alpha(base, 0.18));
                }
                x += 12.0;
                i += 1;
            }
            if content_bottom - content_top > 14.0 {
                s.text(x0.max(g.left) + 6.0, content_top + 4.0, "Adjustment layer · grades tracks below".to_string(), 10.0, with_alpha(c(0xffffff), 0.7));
            }
            s.set_mask(Some(mask));
        }

        // Visible horizontal span of the clip.
        let vx0 = x0.max(g.left);
        let vx1 = x1.min(g.right());

        // Thumbnails.
        if clip.has_picture() && pic_bottom - content_top > 6.0 && !dragged {
            let th = pic_bottom - content_top;
            let aspect = if media.info.width > 0 && media.info.height > 0 {
                media.info.width as f32 / media.info.height as f32
            } else {
                16.0 / 9.0
            };
            let tile_w = (th * aspect).max(8.0);
            let pic_area = rect(x0, content_top, x1, pic_bottom).intersect(&mask);
            let ppf = g.px_per_frame() as f32;
            // (cell, image rect, source secs, exact frame?)
            let mut requests: Vec<(Bounds<Pixels>, Bounds<Pixels>, f64, bool)> = Vec::new();
            if ppf >= 40.0 && clip.kind == ClipKind::Video {
                let first = g.frame_floor(vx0).max(clip.start);
                let last = g.frame_floor(vx1).min(clip.end() - 1);
                for f in first..=last {
                    let (cx0, cx1) = (g.x_of_frame(f), g.x_of_frame(f + 1));
                    let cell = rect(cx0, content_top, cx1, pic_bottom);
                    let mid = (cx0 + cx1) / 2.0;
                    let img = rect(
                        mid - tile_w / 2.0,
                        content_top,
                        mid + tile_w / 2.0,
                        pic_bottom,
                    );
                    requests.push((cell, img, fr.frame_to_seconds(clip.source_frame_at(f)), true));
                }
            } else {
                let k0 = ((vx0 - x0) / tile_w).floor().max(0.0) as i64;
                let k1 = ((vx1 - x0) / tile_w).ceil() as i64;
                for k in k0..k1 {
                    let tx = x0 + k as f32 * tile_w;
                    let cell = rect(tx, content_top, (tx + tile_w).min(x1), pic_bottom);
                    let img = rect(tx, content_top, tx + tile_w, pic_bottom);
                    let offset = ((k as f32 * tile_w) / ppf).floor() as Frame;
                    let f = (clip.start + offset).min(clip.end() - 1);
                    let secs = if clip.kind == ClipKind::Image {
                        0.0
                    } else {
                        fr.frame_to_seconds(clip.source_frame_at(f))
                    };
                    requests.push((cell, img, secs, false));
                }
            }
            for (cell, img_rect, secs, exact) in requests {
                let thumb = self.media.thumbnailer().and_then(|t| {
                    if exact { t.thumbnail_exact(&pic_path, secs) } else { t.thumbnail(&pic_path, secs) }
                });
                let cell_mask = cell.intersect(&pic_area);
                s.set_mask(Some(cell_mask));
                match thumb {
                    Some(frame) => {
                        let image = self.images.get(&frame, KEEP_THUMB);
                        let fitted = crate::preview::contain(
                            img_rect,
                            frame.width as f32,
                            frame.height as f32,
                        );
                        s.quad(cell, ca(0x000000ff));
                        s.push(Prim::Image {
                            b: fitted,
                            img: image,
                        });
                    }
                    None => s.quad(cell, with_alpha(base, 0.25)),
                }
                if ppf >= 40.0 {
                    s.vline(
                        f32::from(cell.origin.x),
                        content_top,
                        pic_bottom,
                        ca(0x00000088),
                        1.0,
                    );
                }
            }
            s.set_mask(Some(mask));
        }

        // Waveform.
        if let Some((wy0, wy1)) = audio_strip {
            let strip = rect(x0, wy0, x1, wy1);
            let strip_color = if clip.kind == ClipKind::Audio {
                with_alpha(base, 0.35 * alpha)
            } else {
                with_alpha(c(theme::LINKED_AUDIO_STRIP), alpha)
            };
            s.quad(strip, strip_color);
            if !dragged {
                let spb = (1.0 / g.pps).log2().floor().exp2().clamp(1.0 / 1024.0, 4.0);
                if let Some(peaks) = self
                    .media
                    .thumbnailer()
                    .and_then(|t| t.waveform(&path, spb))
                {
                    let mid = (wy0 + wy1) / 2.0;
                    let half = (wy1 - wy0) / 2.0 - 1.0;
                    let src0 = fr.frame_to_seconds(clip.source_in);
                    let start_s = fr.frame_to_seconds(clip.start);
                    let step = 2.0f32;
                    let mut x = vx0.floor();
                    let wc = with_alpha(c(theme::WAVEFORM), 0.85 * alpha);
                    while x < vx1 {
                        let sa = src0 + (g.secs_at(x) - start_s);
                        let sb = src0 + (g.secs_at(x + step) - start_s);
                        let i0 = (sa / spb).floor().max(0.0) as usize;
                        let i1 = ((sb / spb).ceil() as usize).max(i0 + 1).min(peaks.len());
                        let peak = if i0 < i1 {
                            peaks[i0..i1].iter().cloned().fold(0.0f32, f32::max)
                        } else {
                            0.0
                        };
                        let h = (peak.clamp(0.0, 1.0) * half).max(0.5);
                        s.quad(rect(x, mid - h, x + step - 0.5, mid + h), wc);
                        x += step;
                    }
                }
            }
        }

        // Label strip.
        s.quad(rect(x0, y + 2.0, x1, content_top), with_alpha(base, alpha));
        let mut lx = vx0 + 5.0;
        if clip.kind == ClipKind::Video && clip.linked_audio {
            // Link indicator: two interlocking rings.
            let ly = y + 5.0;
            s.rquad(
                rect(lx, ly, lx + 9.0, ly + 7.0),
                transparent_black(),
                3.5,
                Some((c(0xffffff), 1.3)),
            );
            s.rquad(
                rect(lx + 5.0, ly + 2.0, lx + 14.0, ly + 9.0),
                transparent_black(),
                3.5,
                Some((c(0xffffff), 1.3)),
            );
            lx += 18.0;
        }
        let kind = match clip.kind {
            ClipKind::Video if clip.linked_audio => "A/V",
            ClipKind::Video => "V",
            ClipKind::Audio => "A",
            ClipKind::Image => "IMG",
            ClipKind::Adjustment => "ADJ",
        };
        let label = format!("{}  ·  {}  ·  {}f", clip.name, kind, clip.duration);
        s.text(
            lx,
            y + 2.5,
            label,
            10.5,
            with_alpha(c(0xffffff), alpha.max(0.6)),
        );

        // Badges pinned to the top-right corner of the visible part of the
        // clip, drawn over the label: "PROXY" (amber) when it plays from a
        // proxy, then "COLOR" when a clip or source grade applies.
        let mut bx1 = x1.min(g.right()) - 4.0;
        if on_proxy && clip.kind == ClipKind::Video {
            const BADGE_W: f32 = 40.0;
            let vx1 = x1.min(g.right());
            if vx1 - vx0 >= BADGE_W + 8.0 {
                bx1 = vx1 - 4.0 - BADGE_W - 4.0;
                let bx1 = vx1 - 4.0;
                let by = y + 3.5;
                let badge = rect(bx1 - BADGE_W, by, bx1, by + theme::CLIP_LABEL_H - 3.0);
                s.rquad(badge, with_alpha(c(theme::PROXY_BADGE), alpha), 3.0, Some((ca(0x00000066), 1.0)));
                s.text(bx1 - BADGE_W + 5.0, by - 0.5, "PROXY", 9.5, with_alpha(c(0x1b1600), alpha));
            }
        }
        let graded = clip.grade().is_some() || (clip.has_picture() && media.color.as_ref().is_some_and(|c| !c.is_identity()));
        if graded {
            const BADGE_W: f32 = 40.0;
            if bx1 - vx0 >= BADGE_W + 4.0 {
                let by = y + 3.5;
                let badge = rect(bx1 - BADGE_W, by, bx1, by + theme::CLIP_LABEL_H - 3.0);
                s.rquad(badge, with_alpha(c(theme::COLOR_BADGE), alpha), 3.0, Some((ca(0x00000066), 1.0)));
                s.text(bx1 - BADGE_W + 5.0, by - 0.5, "COLOR", 9.5, with_alpha(c(0x0b1a20), alpha));
            }
        }

        // Outline.
        if selected {
            s.rquad(
                body,
                transparent_black(),
                4.0,
                Some((c(theme::SELECTED_OUTLINE), 2.0)),
            );
        } else {
            s.rquad(body, transparent_black(), 4.0, Some((ca(0x00000099), 1.0)));
        }
        s.set_mask(Some(lanes));
    }

    // ---------------- render ----------------

    pub fn render_timeline(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let height = (f32::from(window.viewport_size().height) * 0.45).max(250.0);
        let entity = cx.entity();
        let weak = entity.downgrade();
        let cursor = self.cursor_style();

        let lanes = div()
            .id("timeline-lanes")
            .flex_1()
            .h_full()
            .overflow_hidden()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_timeline_mouse_down))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(Self::on_timeline_right_down),
            )
            .on_mouse_move(cx.listener(Self::on_timeline_hover))
            .on_scroll_wheel(cx.listener(Self::on_timeline_scroll))
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        entity.update(cx, |state, _| state.build_scene(bounds))
                    },
                    move |_bounds, scene: Scene, window, cx| {
                        scene.paint(window, cx);
                        let w1 = weak.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _window, cx| {
                            if phase == DispatchPhase::Bubble {
                                w1.update(cx, |s, cx| s.on_drag_move(ev, cx)).ok();
                            }
                        });
                        let w2 = weak.clone();
                        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, cx| {
                            if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                                w2.update(cx, |s, cx| s.on_drag_end(ev, cx)).ok();
                            }
                        });
                    },
                )
                .size_full(),
            );

        div()
            .flex()
            .flex_row()
            .w_full()
            .h(px(height))
            .border_t_1()
            .border_color(c(theme::BORDER))
            .child(self.render_track_headers(cx))
            .child(lanes)
    }

    fn render_track_headers(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let scroll_y = self.scroll_y as f32;
        let tracks: Vec<(usize, TrackId, SharedString, bool, bool, usize)> = self
            .timeline()
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    i,
                    t.id,
                    t.name.clone().into(),
                    t.muted,
                    t.hidden,
                    t.clips.len(),
                )
            })
            .collect();
        let selected = self.selected_track;
        let track_drag = match &self.drag {
            Drag::Track(d) if d.active => Some((d.from, d.slot)),
            _ => None,
        };

        let header_rows = tracks
            .into_iter()
            .map(|(i, id, name, muted, hidden, nclips)| {
                let is_sel = selected == Some(id);
                let top = theme::RULER_H + i as f32 * theme::TRACK_H - scroll_y;
                let dragging = track_drag.is_some_and(|(from, _)| from == i);
                div()
                    .id(("track-header", i))
                    .cursor(if track_drag.is_some() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
                    .when(dragging, |d| d.opacity(0.55))
                    .absolute()
                    .left_0()
                    .top(px(top))
                    .w_full()
                    .h(px(theme::TRACK_H))
                    .flex()
                    .flex_row()
                    .border_b_1()
                    .border_color(c(theme::BORDER))
                    .bg(if is_sel {
                        c(theme::LANE_SELECTED)
                    } else {
                        c(theme::PANEL)
                    })
                    .child(
                        div()
                            .w(px(3.0))
                            .h_full()
                            .when(is_sel, |d| d.bg(c(theme::ACCENT))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .px_2()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(if is_sel { c(0xffffff) } else { c(theme::TEXT) })
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .items_center()
                                    .child(toggle_button(
                                        "M",
                                        muted,
                                        "mute",
                                        i,
                                        theme::ERROR,
                                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let _ = this.apply(
                                                Command::SetTrackMuted {
                                                    track: id,
                                                    muted: !muted,
                                                },
                                                cx,
                                            );
                                        }),
                                    ))
                                    .child(toggle_button(
                                        "H",
                                        hidden,
                                        "hide",
                                        i,
                                        0xe0a030,
                                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let _ = this.apply(
                                                Command::SetTrackHidden {
                                                    track: id,
                                                    hidden: !hidden,
                                                },
                                                cx,
                                            );
                                        }),
                                    ))
                                    .child(
                                        div()
                                            .ml_1()
                                            .text_xs()
                                            .text_color(c(theme::TEXT_DIM))
                                            .child(format!(
                                                "{nclips} clip{}",
                                                if nclips == 1 { "" } else { "s" }
                                            )),
                                    ),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus);
                            this.selected_track = Some(id);
                            this.context_menu = None;
                            // Drag the header up/down to reorder tracks.
                            this.drag = Drag::Track(TrackDrag { track: id, from: i, down: ev.position, active: false, slot: i });
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.selected_track = Some(id);
                            let items = this.track_menu_items(Some(i));
                            this.open_context_menu(ev.position, items, cx);
                        }),
                    )
            });

        div()
            .id("track-headers")
            .relative()
            .w(px(theme::HEADER_W))
            .h_full()
            .overflow_hidden()
            .bg(c(theme::PANEL))
            .border_r_1()
            .border_color(c(theme::BORDER))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                let d = ev.delta.pixel_delta(px(24.0));
                this.scroll_y -= f32::from(d.y) as f64;
                this.clamp_view();
                cx.notify();
            }))
            .children(header_rows)
            .children(track_drag.filter(|(from, slot)| track_drop_index(*from, *slot).is_some()).map(|(_, slot)| {
                // Insertion marker between headers.
                div()
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(px(theme::RULER_H + slot as f32 * theme::TRACK_H - scroll_y - 1.5))
                    .h(px(3.0))
                    .bg(c(theme::ACCENT))
            }))
            .child(
                // Ruler-height top bar (drawn last so it covers scrolled rows).
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(px(theme::RULER_H))
                    .bg(c(theme::RULER_BG))
                    .border_b_1()
                    .border_color(c(theme::BORDER))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(c(theme::TEXT_DIM))
                            .child("TRACKS"),
                    )
                    .child(
                        div()
                            .id("add-track")
                            .px_2()
                            .rounded_sm()
                            .text_sm()
                            .text_color(c(theme::TEXT))
                            .bg(c(theme::PANEL_2))
                            .hover(|s| s.bg(c(theme::ACCENT)))
                            .cursor_pointer()
                            .child("+ Track")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.add_track(None, cx);
                                }),
                            ),
                    ),
            )
    }
}

fn toggle_button(
    label: &'static str,
    on: bool,
    kind: &'static str,
    i: usize,
    on_color: u32,
    listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("{kind}-{i}")))
        .w(px(20.0))
        .h(px(18.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .text_xs()
        .cursor_pointer()
        .border_1()
        .border_color(if on { c(on_color) } else { c(theme::BORDER) })
        .bg(if on {
            with_alpha(c(on_color), 0.35)
        } else {
            c(theme::PANEL_2)
        })
        .text_color(if on { c(0xffffff) } else { c(theme::TEXT_DIM) })
        .hover(|s| s.border_color(c(theme::TEXT_DIM)))
        .child(label)
        .on_mouse_down(MouseButton::Left, listener)
}

/// X positions of ticks for `step` within `[t0, t1]`.
fn tick_positions(step: Step, g: &Geo, t0: f64, t1: f64) -> Vec<f32> {
    let mut out = Vec::new();
    match step {
        Step::Frames(n) => {
            let mut f = (g.fr.seconds_to_frame_floor(t0) / n) * n;
            let end = g.fr.seconds_to_frame_floor(t1) + n;
            while f <= end {
                if f >= 0 {
                    out.push(g.x_of_frame(f));
                }
                f += n;
            }
        }
        Step::Secs(sec) => {
            let mut k = (t0 / sec).floor() as i64;
            while (k as f64) * sec <= t1 + sec {
                let t = k as f64 * sec;
                if t >= 0.0 {
                    out.push(g.x_of_secs(t));
                }
                k += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod track_drag_tests {
    use super::track_drop_index;

    #[test]
    fn drop_index_accounts_for_removed_track() {
        // Track 1 of 4 (slots 0..=4).
        assert_eq!(track_drop_index(1, 0), Some(0)); // to the top
        assert_eq!(track_drop_index(1, 1), None); // its own top edge
        assert_eq!(track_drop_index(1, 2), None); // its own bottom edge
        assert_eq!(track_drop_index(1, 3), Some(2));
        assert_eq!(track_drop_index(1, 4), Some(3)); // to the bottom
        assert_eq!(track_drop_index(0, 4), Some(3));
        assert_eq!(track_drop_index(3, 0), Some(0));
    }
}
