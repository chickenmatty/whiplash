//! Proxy generation: size, timing (frame N of the proxy is frame N of the
//! source), cancellation and path layout.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

fn sample(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples").join(name)
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ve-proxy-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Decodes frame `n` of `path` as gray8 at `w x h`.
fn frame(path: &Path, n: u32, w: u32, h: u32) -> Vec<u8> {
    let out = Command::new(media::ffmpeg_path())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", &format!("select=eq(n\\,{n}),scale={w}:{h}"), "-frames:v", "1"])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .unwrap();
    assert_eq!(out.stdout.len(), (w * h) as usize, "frame {n} of {}", path.display());
    out.stdout
}

fn diff(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.len() as f64
}

fn frame_count(path: &Path) -> u64 {
    let out = Command::new(media::ffprobe_path())
        .args(["-v", "error", "-select_streams", "v:0", "-count_frames"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

#[test]
fn proxy_path_layout() {
    let p = media::proxy_path(Path::new("/m/clips/C0001.MP4"), 960, 540);
    assert_eq!(p, PathBuf::from("/m/clips/Proxies/C0001_960x540.mov"));
}

#[test]
fn half_size_proxy_matches_source_frames() {
    let src = sample("av_30fps.mp4");
    let dir = tmpdir("half");
    let dst = dir.join("av_640x360.mov");
    let mut last = 0.0;
    media::generate_proxy(&src, &dst, 640, 360, false, 6.0, &AtomicBool::new(false), |p| last = p).unwrap();
    assert_eq!(last, 1.0, "progress reaches 100%");
    assert!(!dir.join("av_640x360.partial.mov").exists());

    let info = media::probe(&dst).unwrap();
    assert_eq!((info.width, info.height), (640, 360));
    assert!(!info.has_audio, "proxies are video only");
    assert!((info.duration_seconds.unwrap() - 6.0).abs() < 0.05);
    assert_eq!(frame_count(&dst), frame_count(&src), "same number of frames");

    // Same frame index → nearly identical picture; a different index (the
    // burned-in counter and moving pattern change) → clearly different.
    for n in [0u32, 37, 150] {
        let same = diff(&frame(&src, n, 160, 90), &frame(&dst, n, 160, 90));
        let other = diff(&frame(&src, n, 160, 90), &frame(&dst, n + 3, 160, 90));
        assert!(same < 3.0 && other > same * 2.0, "frame {n}: same={same:.2} other={other:.2}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cancelled_proxy_leaves_no_file() {
    let dir = tmpdir("cancel");
    let dst = dir.join("x.mov");
    let r = media::generate_proxy(&sample("av_30fps.mp4"), &dst, 640, 360, false, 6.0, &AtomicBool::new(true), |_| {});
    assert!(r.is_err());
    assert!(!dst.exists() && !dir.join("x.partial.mov").exists());
    std::fs::remove_dir_all(&dir).ok();
}
