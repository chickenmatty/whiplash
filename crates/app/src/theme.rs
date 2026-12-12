//! Colors and layout constants for the minimal dark theme.

use gpui::{Hsla, Rgba, rgb, rgba};

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn ca(hex_rgba: u32) -> Hsla {
    rgba(hex_rgba).into()
}

pub fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla { a, ..color }
}

#[allow(dead_code)]
pub fn rgba_of(hex: u32) -> Rgba {
    rgb(hex)
}

// Surfaces
pub const BG: u32 = 0x141519;
pub const PANEL: u32 = 0x1b1d23;
pub const PANEL_2: u32 = 0x22252c;
pub const BORDER: u32 = 0x2d3139;
pub const TEXT: u32 = 0xd8dbe2;
pub const TEXT_DIM: u32 = 0x8a909c;
pub const ACCENT: u32 = 0x4f8cff;
pub const ERROR: u32 = 0xff6b6b;

// Timeline
pub const RULER_BG: u32 = 0x1e2026;
pub const RULER_TICK: u32 = 0x5a606c;
pub const LANE_A: u32 = 0x181a1f;
pub const LANE_B: u32 = 0x1c1e24;
pub const LANE_SELECTED: u32 = 0x232838;
pub const PLAYHEAD: u32 = 0xff4d5e;
pub const SNAP: u32 = 0xffd23f;
pub const SELECTED_OUTLINE: u32 = 0xffffff;
/// Fill of the "PROXY" badge on clips that play from a proxy.
pub const PROXY_BADGE: u32 = 0xffcf6b;
/// Fill of the "COLOR" badge on colour-corrected clips.
pub const COLOR_BADGE: u32 = 0x8fdcf0;

// Clip kinds
pub const CLIP_VIDEO_LINKED: u32 = 0x2f6fdb;
pub const CLIP_VIDEO: u32 = 0x6a4fc9;
pub const CLIP_AUDIO: u32 = 0x2a9d68;
pub const CLIP_IMAGE: u32 = 0xc98a2e;
pub const CLIP_ADJUSTMENT: u32 = 0xa5568e;
pub const WAVEFORM: u32 = 0xbff5da;
pub const LINKED_AUDIO_STRIP: u32 = 0x1f6e4c;

// Layout (logical pixels)
pub const RULER_H: f32 = 30.0;
pub const TRACK_H: f32 = 72.0;
pub const HEADER_W: f32 = 168.0;
pub const CLIP_LABEL_H: f32 = 15.0;
pub const LINKED_AUDIO_H: f32 = 16.0;
pub const SNAP_PX: f32 = 8.0;
pub const EDGE_PX: f32 = 6.0;
pub const TOOLBAR_H: f32 = 34.0;
