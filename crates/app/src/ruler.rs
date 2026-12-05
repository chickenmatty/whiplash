//! Adaptive ruler tick computation (pure, unit-tested).

use timeline::{Frame, FrameRate};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Frames(i64),
    Secs(f64),
}

impl Step {
    pub fn seconds(self, fr: FrameRate) -> f64 {
        match self {
            Step::Frames(n) => fr.frame_to_seconds(n),
            Step::Secs(s) => s,
        }
    }
}

pub const LADDER: &[Step] = &[
    Step::Frames(1),
    Step::Frames(2),
    Step::Frames(5),
    Step::Frames(10),
    Step::Secs(1.0),
    Step::Secs(2.0),
    Step::Secs(5.0),
    Step::Secs(10.0),
    Step::Secs(15.0),
    Step::Secs(30.0),
    Step::Secs(60.0),
    Step::Secs(120.0),
    Step::Secs(300.0),
    Step::Secs(600.0),
    Step::Secs(900.0),
    Step::Secs(1800.0),
    Step::Secs(3600.0),
    Step::Secs(7200.0),
];

/// Smallest ladder step whose major ticks are at least `min_px` apart.
pub fn major_step(pps: f64, fr: FrameRate, min_px: f64) -> usize {
    LADDER
        .iter()
        .position(|s| {
            s.seconds(fr) * pps >= min_px
                && !(matches!(s, Step::Frames(n) if fr.frame_to_seconds(*n) >= 1.0))
        })
        .unwrap_or(LADDER.len() - 1)
}

/// Largest smaller ladder step that evenly divides the major step and is at
/// least `min_px` wide.
pub fn minor_step(major: usize, pps: f64, fr: FrameRate, min_px: f64) -> Option<usize> {
    let big = LADDER[major].seconds(fr);
    (0..major).rev().find(|&i| {
        let s = LADDER[i].seconds(fr);
        let ratio = big / s;
        s * pps >= min_px && (ratio - ratio.round()).abs() < 1e-6
    })
}

/// Label for a frame-step tick: `SS:FF` (or `M:SS:FF` past a minute).
pub fn frame_label(frame: Frame, fr: FrameRate) -> String {
    let base = fr.timecode_base();
    let secs = frame / base;
    let ff = frame % base;
    if secs >= 60 {
        format!("{}:{:02}:{:02}", secs / 60, secs % 60, ff)
    } else {
        format!("{:02}:{:02}", secs, ff)
    }
}

/// Label for a seconds-step tick: `Ns`, `M:SS` or `H:MM:SS`.
pub fn secs_label(t: f64, step: f64, view_end: f64) -> String {
    let total = t.round() as i64;
    if step >= 3600.0 || view_end >= 3600.0 {
        format!(
            "{}:{:02}:{:02}",
            total / 3600,
            (total / 60) % 60,
            total % 60
        )
    } else if step >= 60.0 || view_end >= 60.0 {
        format!("{}:{:02}", total / 60, total % 60)
    } else {
        format!("{total}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_wider_steps_when_zoomed_out() {
        let fr = FrameRate::fps(30);
        // 3000 px/s: a frame is 100 px.
        assert_eq!(LADDER[major_step(3000.0, fr, 80.0)], Step::Frames(1));
        // 100 px/s: 1 s = 100 px.
        assert_eq!(LADDER[major_step(100.0, fr, 80.0)], Step::Secs(1.0));
        // 10 px/s: 10 s = 100 px.
        assert_eq!(LADDER[major_step(10.0, fr, 80.0)], Step::Secs(10.0));
        // 400 px/s: 10 frames = 133 px.
        assert_eq!(LADDER[major_step(400.0, fr, 80.0)], Step::Frames(10));
    }

    #[test]
    fn minor_divides_major() {
        let fr = FrameRate::fps(24);
        let major = LADDER.iter().position(|s| *s == Step::Secs(1.0)).unwrap();
        let minor = minor_step(major, 2000.0, fr, 8.0).unwrap();
        // 10 and 5 frames don't divide 24; 2 frames do.
        assert_eq!(LADDER[minor], Step::Frames(2));
    }

    #[test]
    fn labels() {
        let fr = FrameRate::fps(30);
        assert_eq!(frame_label(75, fr), "02:15");
        assert_eq!(frame_label(30 * 61 + 3, fr), "1:01:03");
        assert_eq!(secs_label(5.0, 1.0, 20.0), "5s");
        assert_eq!(secs_label(90.0, 30.0, 200.0), "1:30");
    }
}
