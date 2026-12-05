//! Shared fixtures for the timeline integration tests.
#![allow(dead_code)]

use std::path::PathBuf;

use ::timeline::*;

/// 10 s 1920x1080 video with an audio stream, native 30 fps.
pub fn video_av(seconds: f64) -> MediaInfo {
    MediaInfo {
        path: PathBuf::from("/media/av.mp4"),
        kind: MediaKind::Video,
        duration_seconds: Some(seconds),
        has_video: true,
        has_audio: true,
        width: 1920,
        height: 1080,
        source_fps: Some(30.0),
        has_alpha: false,
    }
}

/// Video without audio.
pub fn video_only(seconds: f64) -> MediaInfo {
    MediaInfo {
        path: PathBuf::from("/media/silent.mp4"),
        has_audio: false,
        source_fps: Some(25.0),
        ..video_av(seconds)
    }
}

/// Audio-only file.
pub fn audio(seconds: f64) -> MediaInfo {
    MediaInfo {
        path: PathBuf::from("/media/tone.wav"),
        kind: MediaKind::Audio,
        duration_seconds: Some(seconds),
        has_video: false,
        has_audio: true,
        width: 0,
        height: 0,
        source_fps: None,
        has_alpha: false,
    }
}

/// RGBA PNG still image.
pub fn png_alpha() -> MediaInfo {
    MediaInfo {
        path: PathBuf::from("/media/circle.png"),
        kind: MediaKind::Image,
        duration_seconds: None,
        has_video: true,
        has_audio: false,
        width: 512,
        height: 512,
        source_fps: None,
        has_alpha: true,
    }
}

/// A 30 fps project with the standard media registered and `n_tracks`
/// empty tracks.
pub struct Fx {
    pub tl: Timeline,
    pub av: MediaId,
    pub silent: MediaId,
    pub wav: MediaId,
    pub png: MediaId,
    pub tracks: Vec<TrackId>,
}

pub fn fx(n_tracks: usize) -> Fx {
    fx_rate(FrameRate::fps(30), n_tracks)
}

pub fn fx_rate(rate: FrameRate, n_tracks: usize) -> Fx {
    let mut tl = Timeline::new(rate, 1920, 1080);
    let av = tl.add_media(video_av(10.0));
    let silent = tl.add_media(video_only(10.0));
    let wav = tl.add_media(audio(4.0));
    let png = tl.add_media(png_alpha());
    let tracks = (0..n_tracks).map(|_| tl.add_track(None, None)).collect();
    Fx { tl, av, silent, wav, png, tracks }
}

/// `(start, duration)` of every clip on a track, in order.
pub fn layout(tl: &Timeline, track: TrackId) -> Vec<(Frame, Frame)> {
    tl.track(track).unwrap().clips.iter().map(|c| (c.start, c.duration)).collect()
}

pub fn ids(tl: &Timeline, track: TrackId) -> Vec<ClipId> {
    tl.track(track).unwrap().clips.iter().map(|c| c.id).collect()
}

/// Asserts the error and that the timeline did not change.
#[track_caller]
pub fn assert_rejected<T: std::fmt::Debug>(
    tl: &mut Timeline,
    expected: EditError,
    f: impl FnOnce(&mut Timeline) -> EditResult<T>,
) {
    let before = tl.clone();
    let r = f(tl);
    assert_eq!(r.unwrap_err(), expected);
    assert_eq!(*tl, before, "failed edit mutated the timeline");
    tl.validate().unwrap();
}
