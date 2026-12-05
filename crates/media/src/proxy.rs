//! Proxy generation: smaller, intra-frame copies of video sources that decode
//! much faster than long-GOP 4K camera files.
//!
//! * Codec: Apple ProRes 422 Proxy (`prores_ks -profile:v 0`) in `.mov`, or
//!   ProRes 4444 when the source has alpha. Every frame is a keyframe, so
//!   seeking and scrubbing are cheap.
//! * Timing: frames are passed through 1:1 (`-fps_mode passthrough`), so
//!   proxy frame N is source frame N and clip positions stay frame-accurate.
//! * Video only: audio always plays from the original file.
//! * Files are written to `<name>.partial.mov` and renamed when complete, so a
//!   cancelled or crashed job never leaves a truncated proxy that would be
//!   picked up for playback.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail};

use crate::ffmpeg::ffmpeg;

/// Folder (next to the source) that holds its proxies.
pub const PROXY_DIR: &str = "Proxies";

/// Where the proxy of `original` at `width x height` lives:
/// `<dir>/Proxies/<stem>_<w>x<h>.mov`.
pub fn proxy_path(original: &Path, width: u32, height: u32) -> PathBuf {
    let dir = original.parent().unwrap_or(Path::new("."));
    let stem = original.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "proxy".into());
    dir.join(PROXY_DIR).join(format!("{stem}_{width}x{height}.mov"))
}

/// Encodes a proxy of `src` into `dst`.
///
/// `duration_s` (the source length) is only used for progress reporting;
/// `progress` receives values in `0..=1`. Setting `cancel` stops the encode
/// promptly and returns an error; no file is left at `dst`.
pub fn generate_proxy(
    src: &Path,
    dst: &Path,
    width: u32,
    height: u32,
    has_alpha: bool,
    duration_s: f64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> anyhow::Result<()> {
    if width == 0 || height == 0 {
        bail!("proxy size must be positive");
    }
    let dir = dst.parent().context("proxy path has no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let partial = dst.with_extension("partial.mov");

    let (profile, pix_fmt) = if has_alpha { ("4", "yuva444p10le") } else { ("0", "yuv422p10le") };
    let mut cmd = ffmpeg();
    cmd.arg("-y")
        .arg("-i")
        .arg(src)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn", "-fps_mode", "passthrough"])
        .args(["-vf", &format!("scale={width}:{height}:flags=bicubic")])
        .args(["-c:v", "prores_ks", "-profile:v", profile, "-pix_fmt", pix_fmt, "-vendor", "apl0"])
        .args(["-progress", "pipe:1", "-nostats", "-f", "mov"])
        .arg(&partial)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("cannot start ffmpeg")?;

    let stdout = child.stdout.take().context("ffmpeg stdout")?;
    let mut cancelled = false;
    for line in BufReader::new(stdout).lines() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            let _ = child.kill();
            break;
        }
        let Ok(line) = line else { break };
        if let Some(us) = line.strip_prefix("out_time_us=") {
            if let (Ok(us), true) = (us.trim().parse::<f64>(), duration_s > 0.0) {
                progress((us / 1e6 / duration_s).clamp(0.0, 1.0));
            }
        }
    }
    let output = child.wait_with_output().context("waiting for ffmpeg")?;
    if cancelled || cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&partial);
        bail!("cancelled");
    }
    if !output.status.success() {
        let _ = std::fs::remove_file(&partial);
        let err = String::from_utf8_lossy(&output.stderr);
        bail!("ffmpeg failed: {}", err.lines().last().unwrap_or("unknown error"));
    }
    std::fs::rename(&partial, dst).with_context(|| format!("cannot move proxy to {}", dst.display()))?;
    progress(1.0);
    Ok(())
}
