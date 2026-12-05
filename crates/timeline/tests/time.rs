//! Frame-rate conversions and frame accuracy.

mod common;
use common::*;
use ::timeline::*;

const NTSC: [(u32, u32); 3] = [(24000, 1001), (30000, 1001), (60000, 1001)];

#[test]
fn from_f64_recognises_common_rates() {
    assert_eq!(FrameRate::from_f64(29.97), FrameRate::new(30000, 1001));
    assert_eq!(FrameRate::from_f64(29.97002997), FrameRate::new(30000, 1001));
    assert_eq!(FrameRate::from_f64(23.976), FrameRate::new(24000, 1001));
    assert_eq!(FrameRate::from_f64(59.94), FrameRate::new(60000, 1001));
    assert_eq!(FrameRate::from_f64(25.0), FrameRate::fps(25));
    assert_eq!(FrameRate::from_f64(24.0), FrameRate::fps(24));
    assert_eq!(FrameRate::from_f64(60.0), FrameRate::fps(60));
    assert_eq!(FrameRate::from_f64(12.5), FrameRate::new(12500, 1000));
}

#[test]
fn frame_duration_and_as_f64() {
    let r = FrameRate::new(30000, 1001);
    assert!((r.as_f64() - 29.970_029_97).abs() < 1e-6);
    assert!((r.frame_duration() - 1001.0 / 30000.0).abs() < 1e-15);
    assert_eq!(FrameRate::default(), FrameRate::fps(30));
}

#[test]
fn ntsc_round_trips_are_exact_over_long_ranges() {
    for (n, d) in NTSC {
        let r = FrameRate::new(n, d);
        // Every frame in the first minute, then sparse up to ~3 hours.
        let frames = (0..3600).chain((3600..700_000).step_by(997));
        for f in frames {
            let s = r.frame_to_seconds(f);
            assert_eq!(r.seconds_to_frame_floor(s), f, "{n}/{d} floor f={f}");
            assert_eq!(r.seconds_to_frame_round(s), f, "{n}/{d} round f={f}");
        }
    }
}

#[test]
fn round_vs_floor_at_boundaries() {
    let r = FrameRate::fps(25); // 40 ms per frame
    // Just before the boundary of frame 10 (0.4 s).
    assert_eq!(r.seconds_to_frame_floor(0.399_999), 9);
    assert_eq!(r.seconds_to_frame_round(0.399_999), 10);
    // Exactly on the boundary: both give the frame.
    assert_eq!(r.seconds_to_frame_floor(0.4), 10);
    assert_eq!(r.seconds_to_frame_round(0.4), 10);
    // Inside frame 10: floor stays, round snaps by the half-frame rule.
    assert_eq!(r.seconds_to_frame_floor(0.419), 10);
    assert_eq!(r.seconds_to_frame_round(0.419), 10);
    assert_eq!(r.seconds_to_frame_round(0.421), 11);
    assert_eq!(r.seconds_to_frame_floor(0.439_999), 10);
    // Halfway rounds up (away from zero).
    assert_eq!(r.seconds_to_frame_round(0.42), 11);

    let ntsc = FrameRate::new(30000, 1001);
    let f100 = ntsc.frame_to_seconds(100);
    let half = ntsc.frame_duration() / 2.0;
    assert_eq!(ntsc.seconds_to_frame_floor(f100 - 1e-7), 99);
    assert_eq!(ntsc.seconds_to_frame_round(f100 - 1e-7), 100);
    assert_eq!(ntsc.seconds_to_frame_floor(f100 + half - 1e-7), 100);
    assert_eq!(ntsc.seconds_to_frame_round(f100 + half - 1e-7), 100);
    assert_eq!(ntsc.seconds_to_frame_round(f100 + half + 1e-7), 101);
}

#[test]
fn whole_frames_in_drops_partial_trailing_frame() {
    let r = FrameRate::fps(30);
    assert_eq!(r.whole_frames_in(10.0), 300);
    assert_eq!(r.whole_frames_in(10.03), 300); // 300.9 frames
    assert_eq!(r.whole_frames_in(10.0333), 300);
    assert_eq!(r.whole_frames_in(10.034), 301);
    assert_eq!(r.whole_frames_in(0.02), 0);
    assert_eq!(r.whole_frames_in(0.0), 0);
    assert_eq!(r.whole_frames_in(-1.0), 0);

    // 10 s at NTSC rates is not a whole number of frames.
    assert_eq!(FrameRate::new(30000, 1001).whole_frames_in(10.0), 299); // 299.7
    assert_eq!(FrameRate::new(24000, 1001).whole_frames_in(10.0), 239); // 239.76
    assert_eq!(FrameRate::new(60000, 1001).whole_frames_in(10.0), 599); // 599.4
    // A duration that *is* an exact number of NTSC frames keeps them all.
    for (n, d) in NTSC {
        let r = FrameRate::new(n, d);
        for f in [1, 240, 1001, 12345] {
            assert_eq!(r.whole_frames_in(r.frame_to_seconds(f)), f);
        }
    }
}

#[test]
fn timecode_formatting() {
    let r = FrameRate::fps(25);
    assert_eq!(r.timecode(0), "00:00:00:00");
    assert_eq!(r.timecode(24), "00:00:00:24");
    assert_eq!(r.timecode(25), "00:00:01:00");
    assert_eq!(r.timecode(25 * 3600 + 25 * 62 + 3), "01:01:02:03");
    assert_eq!(r.timecode(-26), "-00:00:01:01");
    // NTSC uses the nominal (rounded) base, non-drop-frame.
    let n = FrameRate::new(30000, 1001);
    assert_eq!(n.timecode_base(), 30);
    assert_eq!(n.timecode(30), "00:00:01:00");
    assert_eq!(FrameRate::new(24000, 1001).timecode_base(), 24);
    assert_eq!(FrameRate::new(60000, 1001).timecode_base(), 60);
}

#[test]
fn media_length_depends_on_project_rate() {
    for (rate, expected_av, expected_wav) in [
        (FrameRate::fps(30), 300, 120),
        (FrameRate::fps(25), 250, 100),
        (FrameRate::fps(24), 240, 96),
        (FrameRate::fps(60), 600, 240),
        (FrameRate::new(30000, 1001), 299, 119), // 119.88
        (FrameRate::new(24000, 1001), 239, 95),  // 95.904
        (FrameRate::new(60000, 1001), 599, 239), // 239.76
    ] {
        let mut f = fx_rate(rate, 1);
        assert_eq!(f.tl.media_frames(f.av).unwrap(), Some(expected_av), "{rate:?}");
        assert_eq!(f.tl.media_frames(f.wav).unwrap(), Some(expected_wav), "{rate:?}");
        assert_eq!(f.tl.media_frames(f.png).unwrap(), None);
        // A default add_clip takes exactly the whole frames available.
        let c = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
        assert_eq!(f.tl.clip(c).unwrap().duration, expected_av);
        // and one more frame is out of source.
        assert_eq!(
            f.tl.trim_end(c, expected_av + 1).unwrap_err(),
            EditError::OutOfSource { available: expected_av }
        );
    }
}

#[test]
fn image_default_duration_at_various_rates() {
    for (rate, frames) in [
        (FrameRate::fps(30), 150),
        (FrameRate::fps(25), 125),
        (FrameRate::new(30000, 1001), 150), // 149.85 -> rounds to 150
        (FrameRate::new(24000, 1001), 120), // 119.88 -> 120
    ] {
        let mut f = fx_rate(rate, 1);
        let c = f.tl.add_clip(f.tracks[0], f.png, 0, None).unwrap();
        assert_eq!(f.tl.clip(c).unwrap().duration, frames, "{rate:?}");
    }
}

#[test]
fn source_seconds_follow_project_rate() {
    let mut f = fx_rate(FrameRate::new(30000, 1001), 1);
    let c = f.tl.add_clip_from(f.tracks[0], f.av, 100, 30, Some(60)).unwrap();
    let clip = f.tl.clip(c).unwrap().clone();
    assert_eq!(clip.source_frame_at(100), 30);
    assert_eq!(clip.source_frame_at(159), 89);
    let s = clip.source_seconds_at(130, f.tl.frame_rate);
    assert!((s - 60.0 * 1001.0 / 30000.0).abs() < 1e-12);
    assert!(clip.contains(100) && clip.contains(159) && !clip.contains(160) && !clip.contains(99));
}
