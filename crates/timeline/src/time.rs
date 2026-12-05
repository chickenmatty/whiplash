//! Frame-accurate time primitives.
//!
//! Every position and duration on the timeline is an integer number of
//! frames ([`Frame`]) at the project's [`FrameRate`]. Seconds only appear at
//! the boundaries (media probing, audio playback, display), and conversions
//! from seconds always go through an explicit rounding mode, so a clip can
//! never start or end at a sub-frame position.

use serde::{Deserialize, Serialize};

/// A position or duration measured in whole frames at the project frame rate.
pub type Frame = i64;

/// A rational frame rate (`num / den` frames per second), e.g. `30000/1001`
/// for 29.97 fps. Kept rational so NTSC rates stay exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

impl Default for FrameRate {
    fn default() -> Self {
        Self::new(30, 1)
    }
}

impl FrameRate {
    pub const fn new(num: u32, den: u32) -> Self {
        assert!(num > 0 && den > 0, "frame rate must be positive");
        Self { num, den }
    }

    /// Integer frame rate shortcut (`FrameRate::fps(25)`).
    pub const fn fps(fps: u32) -> Self {
        Self::new(fps, 1)
    }

    /// Best rational approximation for a floating point rate as reported by
    /// probes (recognises the common NTSC rates).
    pub fn from_f64(fps: f64) -> Self {
        for (n, d) in [(24000u32, 1001u32), (30000, 1001), (60000, 1001)] {
            if (fps - n as f64 / d as f64).abs() < 0.005 {
                return Self::new(n, d);
            }
        }
        let rounded = fps.round();
        if (fps - rounded).abs() < 0.005 && rounded >= 1.0 {
            return Self::new(rounded as u32, 1);
        }
        Self::new((fps * 1000.0).round().max(1.0) as u32, 1000)
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Duration of a single frame in seconds.
    pub fn frame_duration(self) -> f64 {
        self.den as f64 / self.num as f64
    }

    /// Exact start time of `frame` in seconds.
    pub fn frame_to_seconds(self, frame: Frame) -> f64 {
        frame as f64 * self.den as f64 / self.num as f64
    }

    /// Frame whose start is nearest to `seconds` (used for snapping).
    pub fn seconds_to_frame_round(self, seconds: f64) -> Frame {
        (seconds * self.as_f64()).round() as Frame
    }

    /// Frame containing the instant `seconds` (used for "which frame is
    /// showing at time t").
    pub fn seconds_to_frame_floor(self, seconds: f64) -> Frame {
        // Small epsilon so exact frame boundaries computed in f64 don't fall
        // into the previous frame.
        (seconds * self.as_f64() + 1e-9).floor() as Frame
    }

    /// Number of *whole* frames that fit into `seconds` (used for media
    /// lengths: a partial trailing frame is not usable).
    pub fn whole_frames_in(self, seconds: f64) -> Frame {
        self.seconds_to_frame_floor(seconds).max(0)
    }

    /// Nominal integer frames-per-second used for timecode display.
    pub fn timecode_base(self) -> i64 {
        (self.as_f64().round() as i64).max(1)
    }

    /// `HH:MM:SS:FF` timecode (non-drop-frame).
    pub fn timecode(self, frame: Frame) -> String {
        let sign = if frame < 0 { "-" } else { "" };
        let f = frame.abs();
        let base = self.timecode_base();
        let ff = f % base;
        let total_secs = f / base;
        format!(
            "{sign}{:02}:{:02}:{:02}:{:02}",
            total_secs / 3600,
            (total_secs / 60) % 60,
            total_secs % 60,
            ff
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_are_frame_exact() {
        let r = FrameRate::fps(25);
        assert_eq!(r.seconds_to_frame_round(1.0), 25);
        assert_eq!(r.seconds_to_frame_round(1.019), 25);
        assert_eq!(r.seconds_to_frame_round(1.021), 26);
        assert_eq!(r.seconds_to_frame_floor(r.frame_to_seconds(37)), 37);
        assert_eq!(r.whole_frames_in(2.999), 74);
    }

    #[test]
    fn ntsc_round_trip() {
        let r = FrameRate::from_f64(29.97);
        assert_eq!(r, FrameRate::new(30000, 1001));
        for f in [0, 1, 29, 30, 1799, 107892] {
            assert_eq!(r.seconds_to_frame_floor(r.frame_to_seconds(f)), f);
            assert_eq!(r.seconds_to_frame_round(r.frame_to_seconds(f)), f);
        }
    }

    #[test]
    fn timecode_format() {
        let r = FrameRate::fps(30);
        assert_eq!(r.timecode(0), "00:00:00:00");
        assert_eq!(r.timecode(30 * 61 + 7), "00:01:01:07");
    }
}
