//! Integration tests against the sample media in `samples/` (requires
//! `ffmpeg`/`ffprobe`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use media::{AudioEngine, AudioSegment, FrameServer, ReadyCallback, Thumbnailer, VideoFrame};
use timeline::{FrameRate, MediaKind};

fn sample(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples").join(name)
}

fn counter() -> (ReadyCallback, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let c = n.clone();
    (Arc::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
    }), n)
}

/// Polls `f` every 5 ms until it returns `Some` or `timeout` passes.
fn poll<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

const WAIT: Duration = Duration::from_secs(20);

/// Waits for the exact frame `n` (not a nearby placeholder).
fn exact_frame(fs: &FrameServer, path: &Path, n: i64) -> Arc<VideoFrame> {
    poll(WAIT, || {
        fs.video_frame(path, n);
        fs.cached_video_frame(path, n)
    })
    .unwrap_or_else(|| panic!("frame {n} of {} not decoded", path.display()))
}

#[test]
fn probe_video_with_audio() {
    let info = media::probe(&sample("av_30fps.mp4")).unwrap();
    assert_eq!(info.kind, MediaKind::Video);
    assert!(info.has_video && info.has_audio && !info.has_alpha);
    assert_eq!((info.width, info.height), (1280, 720));
    assert!((info.duration_seconds.unwrap() - 6.0).abs() < 0.1);
    assert!((info.source_fps.unwrap() - 30.0).abs() < 1e-6);
}

#[test]
fn probe_video_only() {
    let info = media::probe(&sample("video_only_25fps.mp4")).unwrap();
    assert_eq!(info.kind, MediaKind::Video);
    assert!(info.has_video && !info.has_audio);
    assert!((info.duration_seconds.unwrap() - 4.0).abs() < 0.1);
    assert!((info.source_fps.unwrap() - 25.0).abs() < 1e-6);
}

#[test]
fn probe_audio() {
    let info = media::probe(&sample("tone.wav")).unwrap();
    assert_eq!(info.kind, MediaKind::Audio);
    assert!(!info.has_video && info.has_audio);
    assert_eq!((info.width, info.height), (0, 0));
    assert!((info.duration_seconds.unwrap() - 5.0).abs() < 0.1);
    assert_eq!(info.source_fps, None);
}

#[test]
fn probe_images() {
    let png = media::probe(&sample("transparent_circle.png")).unwrap();
    assert_eq!(png.kind, MediaKind::Image);
    assert!(png.has_alpha && !png.has_audio);
    assert_eq!((png.width, png.height), (400, 400));
    assert_eq!(png.duration_seconds, None);

    let jpg = media::probe(&sample("opaque.jpg")).unwrap();
    assert_eq!(jpg.kind, MediaKind::Image);
    assert!(!jpg.has_alpha);
    assert_eq!(jpg.duration_seconds, None);
}

#[test]
fn probe_missing_file_fails() {
    assert!(media::probe(&sample("does_not_exist.mp4")).is_err());
}

#[test]
fn frame_server_returns_scaled_bgra_frame() {
    let (cb, ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 640, 640, cb);
    let path = sample("av_30fps.mp4");
    let f = exact_frame(&fs, &path, 10);
    assert_eq!((f.width, f.height), (640, 360));
    assert_eq!(f.image.as_raw().len(), 640 * 360 * 4);
    assert!(f.image.as_raw().as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    assert!(ready.load(Ordering::SeqCst) > 0, "on_ready was called");
}

#[test]
fn frame_server_never_upscales() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 4000, 4000, cb);
    let f = exact_frame(&fs, &sample("av_30fps.mp4"), 0);
    assert_eq!((f.width, f.height), (1280, 720));
}

#[test]
fn different_times_give_different_frames() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 320, 320, cb);
    let path = sample("av_30fps.mp4");
    let a = exact_frame(&fs, &path, 0);
    let b = exact_frame(&fs, &path, 75);
    assert_ne!(a.image.as_raw(), b.image.as_raw());
}

/// Frame N reached by seeking must equal frame N reached by sequential
/// playback from the start, including when the source rate differs from
/// the project rate.
fn assert_seek_matches_sequential(path: &Path, rate: FrameRate, frames: &[i64]) {
    let max = *frames.iter().max().unwrap();
    let (cb, _ready) = counter();
    let seq = FrameServer::new(rate, 160, 160, cb);
    seq.set_playing(true);
    let sequential: Vec<Arc<VideoFrame>> = (0..=max).map(|n| exact_frame(&seq, path, n)).collect();
    for &n in frames {
        let (cb, _ready) = counter();
        let fresh = FrameServer::new(rate, 160, 160, cb);
        let f = exact_frame(&fresh, path, n);
        assert!(
            f.image.as_raw() == sequential[n as usize].image.as_raw(),
            "{}: frame {n} at {rate:?} differs between seek and sequential decode",
            path.display()
        );
    }
}

#[test]
fn seek_is_frame_accurate_same_rate() {
    assert_seek_matches_sequential(&sample("av_30fps.mp4"), FrameRate::fps(30), &[1, 2, 29, 31, 74]);
}

#[test]
fn seek_is_frame_accurate_mixed_rate() {
    // testsrc2 at 25 fps has a moving pattern; sample it at 30 fps.
    let dir = std::env::temp_dir().join(format!("media-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t25.mp4");
    let ok = std::process::Command::new(media::ffmpeg_path())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=25", "-t", "3"])
        .args(["-pix_fmt", "yuv420p"])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    assert_seek_matches_sequential(&path, FrameRate::fps(30), &[3, 4, 5, 9, 10, 16, 40]);
    assert_seek_matches_sequential(&path, FrameRate::new(30000, 1001), &[4, 22]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn requests_past_end_clamp_to_last_frame() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 160, 160, cb);
    let path = sample("av_30fps.mp4");
    let past = exact_frame(&fs, &path, 100_000);
    let last = exact_frame(&fs, &path, 179);
    assert!(Arc::ptr_eq(&past, &last), "frame past the end is the last frame (179)");
}

#[test]
fn closest_frame_is_returned_while_pending() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 160, 160, cb);
    let path = sample("av_30fps.mp4");
    exact_frame(&fs, &path, 30);
    // Far away, so it needs a re-seek; the cached frame 30 stands in.
    let placeholder = fs.video_frame(&path, 150);
    assert!(placeholder.is_some());
}

#[test]
fn prefetch_decodes_without_a_request() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 160, 160, cb);
    let path = sample("av_30fps.mp4");
    fs.set_playing(true);
    fs.prefetch(&path, 90);
    let f = poll(WAIT, || fs.cached_video_frame(&path, 90)).expect("prefetched frame decoded");
    // Same picture a direct request returns.
    let (cb, _ready) = counter();
    let fresh = FrameServer::new(FrameRate::fps(30), 160, 160, cb);
    assert_eq!(f.image.as_raw(), exact_frame(&fresh, &path, 90).image.as_raw());
    // Stills are queued too.
    let png = sample("transparent_circle.png");
    fs.prefetch(&png, 0);
    poll(WAIT, || {
        std::thread::sleep(Duration::from_millis(5));
        fs.image(&png)
    })
    .expect("prefetched still decoded");
}

#[test]
fn prefetch_does_not_pull_a_playing_source_away() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 160, 160, cb);
    let path = sample("av_30fps.mp4");
    fs.set_playing(true);
    exact_frame(&fs, &path, 0);
    // Far beyond the stream window: ignored while the source plays here.
    fs.prefetch(&path, 170);
    for n in 1..=20 {
        exact_frame(&fs, &path, n);
    }
    assert!(fs.cached_video_frame(&path, 170).is_none());
}

#[test]
fn png_alpha_is_preserved_as_bgra() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 1920, 1080, cb);
    let path = sample("transparent_circle.png");
    let f = poll(WAIT, || fs.image(&path)).expect("image decoded");
    assert_eq!((f.width, f.height), (400, 400));
    let px = |x: u32, y: u32| f.image.get_pixel(x, y).0;
    assert_eq!(px(0, 0)[3], 0, "corner is transparent");
    // Source RGBA at the centre is (255, 80, 200, 255): stored as BGRA.
    assert_eq!(px(200, 200), [200, 80, 255, 255]);
}

#[test]
fn still_image_is_scaled_to_fit() {
    let (cb, _ready) = counter();
    let fs = FrameServer::new(FrameRate::fps(30), 100, 50, cb);
    let path = sample("transparent_circle.png");
    let f = poll(WAIT, || fs.image(&path)).expect("image decoded");
    assert_eq!((f.width, f.height), (50, 50));
    assert_eq!(f.image.get_pixel(0, 0).0[3], 0);
    assert_eq!(f.image.get_pixel(25, 25).0[3], 255);
}

#[test]
fn thumbnails_have_requested_height() {
    let (cb, _ready) = counter();
    let th = Thumbnailer::new(48, cb);
    let video = sample("av_30fps.mp4");
    let t = poll(WAIT, || th.thumbnail(&video, 1.0)).expect("video thumbnail");
    assert_eq!(t.height, 48);
    assert_eq!(t.width, 86); // 16:9 rounded to even
    // Past the end still yields a picture (the last available one).
    let end = poll(WAIT, || th.thumbnail(&video, 6.0)).expect("thumbnail at end");
    assert_eq!(end.height, 48);

    let png = sample("transparent_circle.png");
    let p = poll(WAIT, || th.thumbnail(&png, 3.0)).expect("image thumbnail");
    assert_eq!((p.width, p.height), (48, 48));
    assert_eq!(p.image.get_pixel(0, 0).0[3], 0);
}

#[test]
fn waveforms() {
    let (cb, _ready) = counter();
    let th = Thumbnailer::new(48, cb);
    let av = sample("av_30fps.mp4");
    let peaks = poll(WAIT, || th.waveform(&av, 0.1)).expect("waveform");
    assert!((60..=61).contains(&peaks.len()), "covers ~6 s: {}", peaks.len());
    assert!(peaks.iter().all(|p| (0.0..=1.0).contains(p)));
    assert!(peaks[10..50].iter().all(|p| *p > 0.05), "440 Hz tone is audible: {peaks:?}");
    // Finer than the precomputed level, and cached per bucket size.
    let fine = th.waveform(&av, 0.001).unwrap();
    assert!((6000..=6100).contains(&fine.len()));
    assert!(Arc::ptr_eq(&fine, &th.waveform(&av, 0.001).unwrap()));

    // No audio: stays None (the failure is cached, not retried).
    let silent = sample("video_only_25fps.mp4");
    assert!(poll(Duration::from_secs(3), || th.waveform(&silent, 0.1)).is_none());
}

#[test]
fn audio_engine_clock() {
    let (cb, _ready) = counter();
    let engine = match AudioEngine::new(cb) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("skipping audio test: {e}");
            return;
        }
    };
    let tone = sample("tone.wav");
    engine.preload(&tone);
    assert_eq!(engine.position_s(), None);
    engine.play(
        vec![AudioSegment {
            path: tone,
            timeline_start_s: 1.0,
            source_in_s: 0.5,
            duration_s: 2.0,
            gain: 0.0, // silent: tests should not beep
        }],
        0.75,
    );
    let mut last = engine.position_s().expect("playing");
    assert!(last >= 0.75);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(7));
        let p = engine.position_s().unwrap();
        assert!(p >= last, "monotonic");
        last = p;
    }
    // Some devices take a moment to start; allow generous slack.
    assert!(last > 0.8 && last < 0.75 + 0.6, "position advanced plausibly: {last}");
    engine.stop();
    assert_eq!(engine.position_s(), None);
}
