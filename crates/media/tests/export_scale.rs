//! Export of long timelines (windowed rendering) and of sources that are not
//! plain BT.709: HDR (HLG), and full-range BT.601 camcorder files.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use media::{ExportLimits, ExportPass, FrameServer};
use timeline::{FrameRate, Timeline};

fn sample(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples").join(name)
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ve-export-scale-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn ffmpeg(args: &[&str]) -> std::process::Output {
    let out = Command::new(media::ffmpeg_path()).args(["-v", "error", "-y"]).args(args).output().unwrap();
    assert!(out.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out
}

fn probe(path: &Path, args: &[&str]) -> String {
    let out = Command::new(media::ffprobe_path()).args(["-v", "error"]).args(args).arg(path).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn frame_count(path: &Path) -> u64 {
    probe(path, &["-select_streams", "v:0", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"]).parse().unwrap()
}

/// MD5 of every video frame, as decoded.
fn frame_hashes(path: &Path) -> Vec<String> {
    let out = Command::new(media::ffmpeg_path())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}

/// Whole decoded frame `n` as RGB24 at the file's size.
fn rgb_frame(path: &Path, n: u32) -> (u32, u32, Vec<u8>) {
    let w: u32 = probe(path, &["-select_streams", "v:0", "-show_entries", "stream=width", "-of", "csv=p=0"]).parse().unwrap();
    let h: u32 = probe(path, &["-select_streams", "v:0", "-show_entries", "stream=height", "-of", "csv=p=0"]).parse().unwrap();
    let out = ffmpeg(&["-i", path.to_str().unwrap(), "-vf", &format!("select=eq(n\\,{n})"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
    assert_eq!(out.stdout.len(), (w * h * 3) as usize);
    (w, h, out.stdout)
}

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.len() as f64
}

fn mean(a: &[u8]) -> f64 {
    a.iter().map(|v| *v as f64).sum::<f64>() / a.len() as f64
}

fn export(tl: &Timeline, dst: &Path, limits: ExportLimits) {
    media::export_with(tl, dst, &AtomicBool::new(false), limits, |_| {}).unwrap();
}

// ----------------------------------------------------------------------
// Windows
// ----------------------------------------------------------------------

/// 20 video clips of 10 frames on one track, with 1-3 frame stills on the
/// track above, none of them lined up with the video cuts.
fn titled_timeline() -> Timeline {
    let mut tl = Timeline::new(FrameRate::fps(30), 320, 180);
    let video = tl.add_media(media::probe(&sample("video_only_25fps.mp4")).unwrap());
    let still = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    let titles = tl.add_track(Some("Title".into()), None);
    let cuts = tl.add_track(Some("Video".into()), None);
    for i in 0..20 {
        tl.add_clip_from(cuts, video, i * 10, i * 3, Some(10)).unwrap();
    }
    for i in 0..30 {
        tl.add_clip(titles, still, 3 + i * 7, Some(1 + i % 3)).unwrap();
    }
    tl
}

#[test]
fn windows_tile_the_timeline_and_respect_the_limit() {
    let tl = titled_timeline();
    let total = tl.duration();
    for max in [1, 2, 4, 8, 16, 100] {
        let wins = media::export_windows(&tl, ExportPass::Video, max);
        assert_eq!(wins.first().unwrap().0, 0);
        assert_eq!(wins.last().unwrap().1, total, "max {max}");
        for w in wins.windows(2) {
            assert_eq!(w[0].1, w[1].0, "windows are contiguous");
        }
        assert!(wins.iter().all(|(a, b)| a < b), "no empty window");
        if max >= 4 {
            let ctx = media::ExportContext::default();
            for (a, b) in &wins {
                let p = media::export_window_plan(&tl, &ctx, *a, *b).unwrap();
                // Pieces of the clips that cross the edges count too: at most one cut clip each side.
                assert!(p.picture_clips <= max + 2, "{}..{} opens {} clips (max {max})", a, b, p.picture_clips);
            }
        }
    }
    assert_eq!(media::export_windows(&tl, ExportPass::Video, 1000).len(), 1, "everything fits in one window");
    // The audio pass has no clips here: still one window per request, never an empty list.
    assert!(!media::export_windows(&tl, ExportPass::Audio, 4).is_empty());
}

#[test]
fn windows_do_not_cut_video_clips_when_they_can_avoid_it() {
    let tl = titled_timeline();
    let wins = media::export_windows(&tl, ExportPass::Video, 8);
    assert!(wins.len() > 3, "{wins:?}");
    // Video clips are 10 frames long: every window edge is a multiple of 10 (or the end).
    for (_, b) in &wins {
        assert!(*b % 10 == 0 || *b == tl.duration(), "window edge {b} cuts a video clip: {wins:?}");
    }
}

#[test]
fn windows_always_make_progress_even_with_heavy_overlap() {
    // Six tracks with a clip at the same place: more than any limit allows.
    let mut tl = Timeline::new(FrameRate::fps(30), 320, 180);
    let still = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    for _ in 0..6 {
        let t = tl.add_track(None, None);
        for i in 0..5 {
            tl.add_clip(t, still, i * 20, Some(20)).unwrap();
        }
    }
    let wins = media::export_windows(&tl, ExportPass::Video, 2);
    assert_eq!(wins.last().unwrap().1, 100);
    assert!(wins.len() <= 5, "{wins:?}");
}

// ----------------------------------------------------------------------
// Windowed rendering equals single-pass rendering
// ----------------------------------------------------------------------

#[test]
fn windowed_export_matches_a_single_window_export() {
    let mut tl = Timeline::new(FrameRate::fps(30), 320, 180);
    let av = tl.add_media(media::probe(&sample("av_30fps.mp4")).unwrap());
    let still = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    let tone = tl.add_media(media::probe(&sample("tone.wav")).unwrap());
    let t_top = tl.add_track(None, None);
    let t_mid = tl.add_track(None, None);
    let t_music = tl.add_track(None, None);
    // A video clip that spans most windows, so it is cut and reopened mid-way.
    tl.add_clip_from(t_mid, av, 0, 20, Some(150)).unwrap();
    for i in 0..12 {
        tl.add_clip(t_top, still, 5 + i * 13, Some(4)).unwrap();
    }
    tl.add_clip(t_music, tone, 10, Some(120)).unwrap();
    let dir = tmpdir("equal");
    let (one, many) = (dir.join("one.mp4"), dir.join("many.mp4"));
    export(&tl, &one, ExportLimits { video_inputs: 1000, audio_inputs: 1000 });
    let small = ExportLimits { video_inputs: 3, audio_inputs: 1 };
    assert!(media::export_windows(&tl, ExportPass::Video, 3).len() > 3, "the test needs several windows");
    export(&tl, &many, small);

    assert_eq!(frame_count(&one), tl.duration() as u64);
    assert_eq!(tl.duration(), 152);
    assert_eq!(frame_hashes(&one), frame_hashes(&many), "every video frame is identical");
    // Sound: the same samples up to the codec (pieces are cut with 1-sample accuracy).
    let pcm = |p: &Path| -> Vec<f32> {
        let o = ffmpeg(&["-i", p.to_str().unwrap(), "-vn", "-f", "f32le", "-ac", "1", "-ar", "48000", "-"]);
        o.stdout.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect()
    };
    let (a, b) = (pcm(&one), pcm(&many));
    assert_eq!(a.len(), b.len());
    let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.02, "audio differs by {worst}");
    assert!(a.iter().any(|v| v.abs() > 0.1), "there is sound to compare");
}

#[test]
fn three_hundred_clips_export() {
    let mut tl = Timeline::new(FrameRate::fps(25), 320, 180);
    let av = tl.add_media(media::probe(&sample("av_30fps.mp4")).unwrap());
    let silent = tl.add_media(media::probe(&sample("video_only_25fps.mp4")).unwrap());
    let still = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    let titles = tl.add_track(Some("Title".into()), None);
    let video = tl.add_track(Some("Video".into()), None);
    let song = tl.add_track(Some("Song".into()), None);
    let tone = tl.add_media(media::probe(&sample("tone.wav")).unwrap());
    // 200 short video clips back to back, 100 stills on top, sound under everything.
    let mut at = 0;
    for i in 0..200 {
        let (m, src) = if i % 2 == 0 { (av, 10 + (i % 7) * 3) } else { (silent, 5 + (i % 5) * 4) };
        tl.add_clip_from(video, m, at, src, Some(4 + i % 3)).unwrap();
        at += 4 + i % 3;
    }
    for i in 0..100 {
        tl.add_clip(titles, still, 2 + i * 10, Some(1 + i % 3)).unwrap();
    }
    for i in 0..4 {
        tl.add_clip(song, tone, i * 125, None).unwrap();
    }
    let clips: usize = tl.tracks.iter().map(|t| t.clips.len()).sum();
    assert!(clips >= 300, "{clips} clips");

    // No window may open more clips than the limits (plus pieces cut at their edges).
    let ctx = media::ExportContext::default();
    let vw = media::export_windows(&tl, ExportPass::Video, media::MAX_VIDEO_INPUTS);
    assert!(vw.len() > 10, "a long timeline is rendered in many windows");
    for (a, b) in &vw {
        let p = media::export_window_plan(&tl, &ctx, *a, *b).unwrap();
        assert!(p.video.inputs.len() <= media::MAX_VIDEO_INPUTS + 2, "{a}..{b}: {} inputs", p.video.inputs.len());
    }
    for (a, b) in media::export_windows(&tl, ExportPass::Audio, media::MAX_AUDIO_INPUTS) {
        let p = media::export_window_plan(&tl, &ctx, a, b).unwrap();
        assert!(p.audio.map_or(0, |g| g.inputs.len()) <= media::MAX_AUDIO_INPUTS + 2);
    }

    let dir = tmpdir("many");
    let out = dir.join("out.mp4");
    let started = Instant::now();
    media::export(&tl, &out, &AtomicBool::new(false), |_| {}).unwrap();
    eprintln!("300 clips exported in {:?}", started.elapsed());
    assert_eq!(frame_count(&out), tl.duration() as u64);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "only the output is left");
}

// ----------------------------------------------------------------------
// Colour
// ----------------------------------------------------------------------

/// A 2 s 640x360 HLG clip (BT.2020, 10 bit ProRes) of colour bars.
fn hlg_clip(dir: &Path) -> PathBuf {
    let p = dir.join("hlg.mov");
    ffmpeg(&[
        "-f", "lavfi", "-i", "smptebars=size=640x360:rate=25", "-t", "2",
        "-vf", "format=yuv422p10le,setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc=arib-std-b67:range=tv",
        "-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le",
        "-colorspace", "bt2020nc", "-color_primaries", "bt2020", "-color_trc", "arib-std-b67", "-color_range", "tv",
        p.to_str().unwrap(),
    ]);
    p
}

fn one_clip_timeline(path: &Path, w: u32, h: u32) -> Timeline {
    let mut tl = Timeline::new(FrameRate::fps(25), w, h);
    let m = tl.add_media(media::probe(path).unwrap());
    let t = tl.add_track(None, None);
    tl.add_clip(t, m, 0, None).unwrap();
    tl
}

#[test]
fn hlg_sources_are_tone_mapped_to_sdr() {
    let dir = tmpdir("hlg");
    let hdr = hlg_clip(&dir);
    assert_eq!(media::detect_hdr(&hdr), Some(media::Hdr::Hlg));
    assert_eq!(media::detect_hdr(&sample("av_30fps.mp4")), None);
    assert_eq!(media::detect_hdr(&sample("opaque.jpg")), None);
    assert_eq!(media::detect_hdr(&dir.join("missing.mov")), None);

    // The same pictures tagged as plain SDR: what the export used to produce for HDR.
    let sdr = dir.join("sdr.mov");
    ffmpeg(&[
        "-f", "lavfi", "-i", "smptebars=size=640x360:rate=25", "-t", "2",
        "-vf", "format=yuv422p10le,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv",
        "-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le",
        "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv",
        sdr.to_str().unwrap(),
    ]);
    assert_eq!(media::detect_hdr(&sdr), None);

    let (a, b) = (dir.join("hdr.mp4"), dir.join("sdr.mp4"));
    export(&one_clip_timeline(&hdr, 640, 360), &a, ExportLimits::default());
    export(&one_clip_timeline(&sdr, 640, 360), &b, ExportLimits::default());
    assert_eq!(probe(&a, &["-select_streams", "v:0", "-show_entries", "stream=color_space", "-of", "csv=p=0"]), "bt709");
    assert_eq!(probe(&a, &["-select_streams", "v:0", "-show_entries", "stream=pix_fmt", "-of", "csv=p=0"]), "yuv420p");
    let (_, _, tone_mapped) = rgb_frame(&a, 10);
    let (_, _, untouched) = rgb_frame(&b, 10);
    let diff = mean_abs_diff(&tone_mapped, &untouched);
    assert!(diff > 8.0, "tone mapping changes the picture (mean difference {diff})");
    // Neither blown out nor crushed.
    let m = mean(&tone_mapped);
    assert!((30.0..215.0).contains(&m), "mean level {m}");
}

#[test]
fn preview_and_export_tone_map_the_same_way() {
    let dir = tmpdir("hlg-preview");
    let hdr = hlg_clip(&dir);
    let out = dir.join("out.mp4");
    export(&one_clip_timeline(&hdr, 640, 360), &out, ExportLimits::default());
    let (_, _, exported) = rgb_frame(&out, 10);

    let server = FrameServer::new(FrameRate::fps(25), 640, 360, Arc::new(|| {}));
    let deadline = Instant::now() + Duration::from_secs(30);
    let frame = loop {
        server.video_frame(&hdr, 10);
        if let Some(f) = server.cached_video_frame(&hdr, 10) {
            break f;
        }
        assert!(Instant::now() < deadline, "preview frame never decoded");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!((frame.width, frame.height), (640, 360));
    // BGRA → RGB24.
    let preview: Vec<u8> = frame.image.as_raw().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let diff = mean_abs_diff(&preview, &exported);
    assert!(diff < 5.0, "preview and export differ by {diff} levels on average");
}

#[test]
fn full_range_bt601_camcorder_footage_keeps_its_colours() {
    // Like the Kodak files: 4:3, yuvj420p (full range), tagged BT.470 BG.
    let dir = tmpdir("sd");
    let src = dir.join("kodak.mp4");
    ffmpeg(&[
        "-f", "lavfi", "-i", "smptebars=size=640x480:rate=25", "-t", "2",
        "-vf", "scale=out_color_matrix=bt601:out_range=pc,format=yuvj420p",
        "-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuvj420p",
        "-colorspace", "bt470bg", "-color_range", "pc",
        src.to_str().unwrap(),
    ]);
    assert_eq!(probe(&src, &["-select_streams", "v:0", "-show_entries", "stream=pix_fmt", "-of", "csv=p=0"]), "yuvj420p");
    let out = dir.join("out.mp4");
    export(&one_clip_timeline(&src, 640, 480), &out, ExportLimits::default());
    // What ffmpeg itself shows for the source (honouring its tags) is the reference.
    let (_, _, reference) = rgb_frame(&src, 10);
    let (_, _, exported) = rgb_frame(&out, 10);
    let diff = mean_abs_diff(&reference, &exported);
    assert!(diff < 3.0, "colours drifted by {diff} levels on average");
}
