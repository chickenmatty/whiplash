//! Export: the filter graph (pure) and real renders checked with ffprobe and
//! decoded pixels.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use timeline::{Encoding, FrameRate, Quality, SettingsChange, Timeline, VideoCodec};

fn sample(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples").join(name)
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ve-export-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A project at `fps` with the given canvas, and the sample media added.
struct Project {
    tl: Timeline,
    av: timeline::MediaId,
    silent: timeline::MediaId,
    tone: timeline::MediaId,
    circle: timeline::MediaId,
    photo: timeline::MediaId,
}

fn project(fps: u32, w: u32, h: u32) -> Project {
    let mut tl = Timeline::new(FrameRate::fps(fps), w, h);
    let mut add = |name: &str| tl.add_media(media::probe(&sample(name)).unwrap());
    let av = add("av_30fps.mp4");
    let silent = add("video_only_25fps.mp4");
    let tone = add("tone.wav");
    let circle = add("transparent_circle.png");
    let photo = add("opaque.jpg");
    Project { tl, av, silent, tone, circle, photo }
}

fn run(tl: &Timeline, dst: &Path) -> anyhow::Result<()> {
    media::export(tl, dst, &AtomicBool::new(false), |_| {})
}

fn probe_json(path: &Path, args: &[&str]) -> String {
    let out = Command::new(media::ffprobe_path()).args(["-v", "error"]).args(args).arg(path).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn video_field(path: &Path, field: &str) -> String {
    probe_json(path, &["-select_streams", "v:0", "-show_entries", &format!("stream={field}"), "-of", "csv=p=0"])
}

fn frame_count(path: &Path) -> u64 {
    probe_json(path, &["-select_streams", "v:0", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .parse()
        .unwrap()
}

fn has_audio(path: &Path) -> bool {
    !probe_json(path, &["-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]).is_empty()
}

fn audio_seconds(path: &Path) -> f64 {
    probe_json(path, &["-select_streams", "a:0", "-show_entries", "stream=duration", "-of", "csv=p=0"]).parse().unwrap()
}

/// RGB of pixel `(x, y)` of frame `n`, decoded at the file's own size.
fn pixel(path: &Path, n: u32, x: u32, y: u32) -> [u8; 3] {
    let w: u32 = video_field(path, "width").parse().unwrap();
    let h: u32 = video_field(path, "height").parse().unwrap();
    let out = Command::new(media::ffmpeg_path())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", &format!("select=eq(n\\,{n})"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap();
    assert_eq!(out.stdout.len(), (w * h * 3) as usize, "frame {n}");
    let i = ((y * w + x) * 3) as usize;
    [out.stdout[i], out.stdout[i + 1], out.stdout[i + 2]]
}

fn near(a: [u8; 3], b: [u8; 3], tol: i32) -> bool {
    a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= tol)
}

fn brightness(p: [u8; 3]) -> i32 {
    p.iter().map(|v| *v as i32).sum::<i32>() / 3
}

// ----------------------------------------------------------------------
// Plan (no ffmpeg needed)
// ----------------------------------------------------------------------

#[test]
fn empty_timeline_cannot_be_exported() {
    let tl = Timeline::default();
    let err = media::export_plan(&tl, &media::ExportContext::default()).unwrap_err();
    assert!(err.to_string().contains("empty"), "{err}");
    let dir = tmpdir("empty");
    assert!(run(&tl, &dir.join("out.mp4")).is_err());
    assert!(!dir.join("out.mp4").exists());
}

#[test]
fn plan_counts_visible_and_audible_clips() {
    let mut p = project(30, 640, 360);
    let t1 = p.tl.add_track(Some("top".into()), None);
    let t2 = p.tl.add_track(Some("bottom".into()), None);
    let t3 = p.tl.add_track(Some("music".into()), None);
    p.tl.add_clip(t1, p.circle, 0, Some(60)).unwrap();
    p.tl.add_clip(t2, p.av, 0, None).unwrap(); // video + linked audio
    p.tl.add_clip(t3, p.tone, 0, Some(90)).unwrap();

    let plan = media::export_plan(&p.tl, &media::ExportContext::default()).unwrap();
    assert_eq!(plan.frames, 180);
    assert_eq!(plan.picture_clips, 2);
    assert_eq!(plan.audio_clips, 2);
    assert!(plan.audio.is_some());
    // Pictures and sound are rendered by separate runs, each with its own inputs.
    assert_eq!(plan.video.inputs.len(), 2, "circle and the video");
    assert_eq!(plan.audio.as_ref().unwrap().inputs.len(), 2, "the video's sound and the tone");

    // Hidden tracks lose their picture, muted tracks their sound.
    p.tl.set_track_hidden(t1, true).unwrap();
    p.tl.set_track_muted(t3, true).unwrap();
    let plan = media::export_plan(&p.tl, &media::ExportContext::default()).unwrap();
    assert_eq!((plan.picture_clips, plan.audio_clips), (1, 1));
    assert_eq!(plan.video.inputs.len(), 1, "a hidden image needs no input");
    assert_eq!(plan.audio.as_ref().unwrap().inputs.len(), 1, "a muted tone needs no input");

    p.tl.set_track_muted(t2, true).unwrap();
    let plan = media::export_plan(&p.tl, &media::ExportContext::default()).unwrap();
    assert!(plan.audio.is_none());
    assert_eq!(plan.frames, 180, "length still follows the muted and hidden clips");
}

#[test]
fn plan_stacks_the_bottom_track_first() {
    let mut p = project(30, 640, 360);
    let top = p.tl.add_track(Some("top".into()), None);
    let bottom = p.tl.add_track(Some("bottom".into()), None);
    p.tl.add_clip(top, p.circle, 0, Some(30)).unwrap();
    p.tl.add_clip(bottom, p.photo, 0, Some(30)).unwrap();
    let plan = media::export_plan(&p.tl, &media::ExportContext::default()).unwrap();
    // Input 0 is the bottom track's photo: it is composited first.
    assert!(plan.video.inputs[0].path.ends_with("opaque.jpg"), "{:?}", plan.video.inputs);
    assert!(plan.video.inputs[1].path.ends_with("transparent_circle.png"));
    let first = plan.video.filter.find("[v0][c1]overlay").expect("first overlay is on the canvas");
    let second = plan.video.filter.find("[v1][c2]overlay").expect("second overlay is on the first");
    assert!(first < second);
}

#[test]
fn plan_uses_original_files_and_exact_cuts() {
    let mut p = project(30, 640, 360);
    let t = p.tl.add_track(None, None);
    // 1 s into the source, 2 s long, starting at 5 s on the timeline.
    p.tl.add_clip_from(t, p.av, 150, 30, Some(60)).unwrap();
    // A proxy must never be used for export.
    p.tl.set_media_proxy(p.av, Some(timeline::Proxy { path: "/nope/proxy.mov".into(), width: 320, height: 180 })).unwrap();
    let plan = media::export_plan(&p.tl, &media::ExportContext::default()).unwrap();
    assert_eq!(plan.frames, 210);
    assert!(plan.video.inputs[0].path.ends_with("av_30fps.mp4"));
    assert_eq!(&plan.video.inputs[0].options[..2], ["-ss", "1.000000"]);
    // One frame past the clip so overlay keeps its last frame (hidden by `enable`).
    assert!(plan.video.filter.contains("trim=end_frame=61"), "{}", plan.video.filter);
    let audio = plan.audio.unwrap();
    assert!(audio.filter.contains("adelay=240000S|240000S"), "5 s at 48 kHz: {}", audio.filter);
    assert!(audio.filter.contains("atrim=end_sample=96000"), "2 s at 48 kHz");
}

// ----------------------------------------------------------------------
// Real renders
// ----------------------------------------------------------------------

#[test]
fn exports_h264_with_exact_length_size_and_audio() {
    let mut p = project(30, 640, 360);
    let t = p.tl.add_track(None, None);
    p.tl.add_clip(t, p.av, 0, Some(45)).unwrap();
    let dir = tmpdir("basic");
    let out = dir.join("out.mp4");
    let mut last = 0.0;
    media::export(&p.tl, &out, &AtomicBool::new(false), |v| last = v).unwrap();
    assert_eq!(last, 1.0);
    assert_eq!(video_field(&out, "codec_name"), "h264");
    assert_eq!(video_field(&out, "width"), "640");
    assert_eq!(video_field(&out, "height"), "360");
    assert_eq!(video_field(&out, "r_frame_rate"), "30/1");
    assert_eq!(video_field(&out, "pix_fmt"), "yuv420p");
    assert_eq!(video_field(&out, "color_space"), "bt709");
    assert_eq!(frame_count(&out), 45);
    assert!(has_audio(&out));
    assert!((audio_seconds(&out) - 1.5).abs() < 0.05, "audio is {}s", audio_seconds(&out));
    assert!(!dir.join(".out.mp4.partial").exists(), "no partial file is left behind");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn gaps_are_black_and_silent_and_clips_appear_on_time() {
    let mut p = project(30, 320, 180);
    let t = p.tl.add_track(None, None);
    // 1 s gap, then a 1 s clip.
    p.tl.add_clip(t, p.av, 30, Some(30)).unwrap();
    let dir = tmpdir("gap");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert_eq!(frame_count(&out), 60);
    // testsrc2 has plenty of non-black pixels in the middle of the frame.
    let mid = |n| brightness(pixel(&out, n, 160, 90));
    assert!(mid(0) < 20 && mid(29) < 20, "gap is black: {} {}", mid(0), mid(29));
    let lit: i32 = (0..180).step_by(20).map(|x| brightness(pixel(&out, 45, x, 90))).max().unwrap();
    assert!(lit > 40, "clip is visible after the gap");
    // The first frame of the clip must already be the clip (no black frame, no late start).
    let first: i32 = (0..320).step_by(8).map(|x| brightness(pixel(&out, 30, x, 90))).max().unwrap();
    let before: i32 = (0..320).step_by(8).map(|x| brightness(pixel(&out, 29, x, 90))).max().unwrap();
    assert!(first > 40, "frame 30 shows the clip");
    assert!(before < 20, "frame 29 is still black");
}

#[test]
fn clip_ends_on_its_last_frame() {
    let mut p = project(30, 320, 180);
    let t = p.tl.add_track(None, None);
    let t2 = p.tl.add_track(None, None);
    // A 1 s clip on the top track over 2 s of a different picture below.
    p.tl.add_clip(t, p.circle, 10, Some(20)).unwrap();
    p.tl.add_clip(t2, p.photo, 0, Some(60)).unwrap();
    let dir = tmpdir("end");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert_eq!(frame_count(&out), 60);
    let centre = |n| pixel(&out, n, 160, 90);
    // The circle (purple-ish: r 255, g 80, b 200) covers the centre on frames 10..30 only.
    let purple = [255u8, 80, 200];
    assert!(!near(centre(9), purple, 60), "{:?}", centre(9));
    assert!(near(centre(10), purple, 60), "{:?}", centre(10));
    assert!(near(centre(29), purple, 60), "{:?}", centre(29));
    assert!(!near(centre(30), purple, 60), "{:?}", centre(30));
}

#[test]
fn transparent_png_keeps_alpha_and_uses_bt709_colours() {
    let mut p = project(30, 400, 400);
    let t = p.tl.add_track(None, None);
    p.tl.add_clip(t, p.circle, 0, Some(10)).unwrap();
    let dir = tmpdir("alpha");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert_eq!(frame_count(&out), 10);
    // Corners are transparent: black canvas. Centre is the opaque circle colour.
    assert!(brightness(pixel(&out, 3, 4, 4)) < 12, "{:?}", pixel(&out, 3, 4, 4));
    let c = pixel(&out, 3, 200, 200);
    assert!(near(c, [255, 80, 200], 14), "centre colour {c:?}");
    assert!(!has_audio(&out), "no audio clips, no audio stream");
}

#[test]
fn images_are_fitted_and_centred_in_the_canvas() {
    // 800x600 photo on a 1280x360 canvas: fitted to 480x360 and centred, black bars either side.
    let mut p = project(30, 1280, 360);
    let t = p.tl.add_track(None, None);
    p.tl.add_clip(t, p.photo, 0, Some(5)).unwrap();
    let dir = tmpdir("fit");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert!(brightness(pixel(&out, 2, 100, 180)) < 12, "left bar is black");
    assert!(brightness(pixel(&out, 2, 1180, 180)) < 12, "right bar is black");
    let picture: i32 = (400..880).step_by(20).map(|x| brightness(pixel(&out, 2, x, 180))).max().unwrap();
    assert!(picture > 30, "the picture is in the middle");
}

#[test]
fn mixed_frame_rates_audio_overlap_and_offsets() {
    // A 25 fps source in a 24 fps project, music underneath and a late audio clip.
    let mut p = project(24, 320, 180);
    let v = p.tl.add_track(None, None);
    let a = p.tl.add_track(None, None);
    let a2 = p.tl.add_track(None, None);
    p.tl.add_clip(v, p.silent, 12, Some(48)).unwrap();
    p.tl.add_clip(a, p.tone, 0, Some(24)).unwrap();
    p.tl.add_clip(a2, p.tone, 72, Some(24)).unwrap();
    let dir = tmpdir("mixed");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert_eq!(video_field(&out, "r_frame_rate"), "24/1");
    assert_eq!(frame_count(&out), 96);
    assert!(has_audio(&out));
    assert!((audio_seconds(&out) - 4.0).abs() < 0.05, "audio is {}s", audio_seconds(&out));
}

#[test]
fn audio_lands_at_the_right_time() {
    // Only a tone, from 1 s to 2 s of a 3 s project (the project is as long as its last clip,
    // so a 1 s video clip pads it to 3 s).
    let mut p = project(30, 160, 90);
    let v = p.tl.add_track(None, None);
    let a = p.tl.add_track(None, None);
    p.tl.add_clip(v, p.silent, 60, Some(30)).unwrap();
    p.tl.add_clip(a, p.tone, 30, Some(30)).unwrap();
    let dir = tmpdir("audio");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    // RMS of each of the three seconds.
    let rms: Vec<f64> = (0..3)
        .map(|s| {
            let o = Command::new(media::ffmpeg_path())
                .args(["-v", "error", "-ss", &s.to_string(), "-t", "1", "-i"])
                .arg(&out)
                .args(["-vn", "-f", "f32le", "-ac", "1", "-ar", "48000", "-"])
                .output()
                .unwrap();
            let samples: Vec<f32> = o.stdout.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
            assert!(samples.len() > 40000, "second {s} has audio data");
            (samples.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
        })
        .collect();
    assert!(rms[0] < 0.01 && rms[2] < 0.01, "silent outside the clip: {rms:?}");
    assert!(rms[1] > 0.05, "tone in the middle second: {rms:?}");
}

#[test]
fn prores_and_h265_encodings() {
    let mut p = project(30, 320, 180);
    let t = p.tl.add_track(None, None);
    p.tl.add_clip(t, p.av, 0, Some(15)).unwrap();
    let dir = tmpdir("codecs");

    let enc = |c| SettingsChange { encoding: Some(Encoding { video_codec: c, quality: Quality::Low, audio_bitrate_kbps: 128 }), ..Default::default() };
    p.tl.apply_settings(enc(VideoCodec::ProRes)).unwrap();
    let mov = dir.join("out.mov");
    run(&p.tl, &mov).unwrap();
    assert_eq!(video_field(&mov, "codec_name"), "prores");
    assert_eq!(probe_json(&mov, &["-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]), "pcm_s16le");
    assert_eq!(frame_count(&mov), 15);

    p.tl.apply_settings(enc(VideoCodec::H265)).unwrap();
    let hevc = dir.join("out.mp4");
    run(&p.tl, &hevc).unwrap();
    assert_eq!(video_field(&hevc, "codec_name"), "hevc");
    assert_eq!(frame_count(&hevc), 15);
}

#[test]
fn ntsc_frame_rate_is_exact() {
    let mut p = project(30, 160, 90);
    p.tl.apply_settings(SettingsChange { frame_rate: Some(FrameRate::new(30000, 1001)), ..Default::default() }).unwrap();
    let t = p.tl.add_track(None, None);
    p.tl.add_clip(t, p.av, 5, Some(100)).unwrap();
    let dir = tmpdir("ntsc");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert_eq!(video_field(&out, "r_frame_rate"), "30000/1001");
    assert_eq!(frame_count(&out), 105);
    assert!((audio_seconds(&out) - 105.0 * 1001.0 / 30000.0).abs() < 0.05);
}

#[test]
fn many_clips_in_one_export() {
    // 30 one-second pieces of the same video on two tracks.
    let mut p = project(30, 160, 90);
    let t1 = p.tl.add_track(None, None);
    let t2 = p.tl.add_track(None, None);
    for i in 0..15 {
        p.tl.add_clip_from(t1, p.av, i * 30, (i % 5) * 30, Some(30)).unwrap();
        p.tl.add_clip_from(t2, p.silent, i * 30, 0, Some(25)).unwrap();
    }
    let dir = tmpdir("many");
    let out = dir.join("out.mp4");
    run(&p.tl, &out).unwrap();
    assert_eq!(frame_count(&out), 450);
}

#[test]
fn replaces_an_existing_file_and_reports_a_missing_folder() {
    let mut p = project(30, 160, 90);
    let t = p.tl.add_track(None, None);
    p.tl.add_clip(t, p.silent, 0, Some(10)).unwrap();
    let dir = tmpdir("replace");
    let out = dir.join("out.mp4");
    std::fs::write(&out, b"old").unwrap();
    run(&p.tl, &out).unwrap();
    assert_eq!(frame_count(&out), 10);

    let err = run(&p.tl, &dir.join("missing/out.mp4")).unwrap_err();
    assert!(err.to_string().contains("does not exist"), "{err}");
}

#[test]
fn cancelling_leaves_nothing_behind() {
    let mut p = project(30, 1280, 720);
    let t = p.tl.add_track(None, None);
    for i in 0..4 {
        p.tl.add_clip(t, p.av, i * 180, None).unwrap();
    }
    let dir = tmpdir("cancel");
    let out = dir.join("out.mp4");
    std::fs::write(&out, b"previous export").unwrap();

    // Cancel as soon as the first progress report arrives.
    let cancel = AtomicBool::new(false);
    let err = media::export(&p.tl, &out, &cancel, |_| cancel.store(true, Ordering::Relaxed)).unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert_eq!(std::fs::read(&out).unwrap(), b"previous export", "the old file is untouched");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no partial file");

    // Already cancelled before it starts.
    let err = media::export(&p.tl, &dir.join("never.mp4"), &AtomicBool::new(true), |_| {}).unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert!(!dir.join("never.mp4").exists());
}

#[test]
fn ffmpeg_failure_is_reported_and_cleaned_up() {
    let mut p = project(30, 160, 90);
    let t = p.tl.add_track(None, None);
    let dir = tmpdir("fail");
    // A source that vanished after it was imported.
    let copy = dir.join("moved.mp4");
    std::fs::copy(sample("video_only_25fps.mp4"), &copy).unwrap();
    let m = p.tl.add_media(media::probe(&copy).unwrap());
    p.tl.add_clip(t, m, 0, Some(10)).unwrap();
    std::fs::remove_file(&copy).unwrap();
    let out = dir.join("out.mp4");
    let err = run(&p.tl, &out).unwrap_err();
    assert!(err.to_string().contains("ffmpeg failed"), "{err}");
    assert!(!out.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no partial file");
}
