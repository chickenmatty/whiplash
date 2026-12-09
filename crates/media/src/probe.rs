//! Media probing: ffprobe for audio/video, the `image` crate for stills.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, bail};
use image::metadata::Orientation;
use image::{ImageDecoder, ImageReader};
use serde_json::Value;
use timeline::{MediaInfo, MediaKind};

use crate::ffmpeg::ffprobe_path;

/// File extensions treated as still images without sniffing.
const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "tga", "ico", "qoi", "pnm", "pbm",
    "pgm", "ppm", "pam", "exr", "hdr", "dds", "ff",
];

/// Whether `path` has a still-image extension (cheap, no I/O).
pub fn has_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Whether `path` is a still image, by extension or by sniffing its magic
/// bytes with the `image` crate.
pub fn is_image(path: &Path) -> bool {
    has_image_extension(path)
        || ImageReader::open(path)
            .ok()
            .and_then(|r| r.with_guessed_format().ok())
            .is_some_and(|r| r.format().is_some())
}

/// What the frame decoders need beyond [`MediaInfo`].
pub struct VideoDetails {
    /// Explicit decoder to use (`libvpx-vp9` for VP9 with alpha: ffmpeg's
    /// native VP8/VP9 decoders drop the alpha plane).
    pub decoder: Option<&'static str>,
    /// HLG/PQ source that needs tone mapping to look right in SDR.
    pub hdr: Option<crate::hdr::Hdr>,
}

pub fn probe(path: &Path) -> anyhow::Result<MediaInfo> {
    if is_image(path) {
        probe_image(path)
    } else {
        Ok(probe_av(path)?.0)
    }
}

fn probe_image(path: &Path) -> anyhow::Result<MediaInfo> {
    let mut decoder = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .with_guessed_format()?
        .into_decoder()
        .with_context(|| format!("decoding {}", path.display()))?;
    let (mut width, mut height) = decoder.dimensions();
    if rotates_90(decoder.orientation().unwrap_or(Orientation::NoTransforms)) {
        std::mem::swap(&mut width, &mut height);
    }
    Ok(MediaInfo {
        path: path.to_path_buf(),
        kind: MediaKind::Image,
        duration_seconds: None,
        has_video: true,
        has_audio: false,
        width,
        height,
        source_fps: None,
        has_alpha: decoder.color_type().has_alpha(),
    })
}

pub fn rotates_90(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Probes an audio/video file with ffprobe. `width`/`height` are the
/// *display* size (sample aspect ratio applied, rotation metadata honoured),
/// which is the size ffmpeg's frames have after autorotation.
pub fn probe_av(path: &Path) -> anyhow::Result<(MediaInfo, VideoDetails)> {
    let out = Command::new(ffprobe_path())
        .args(["-v", "error", "-of", "json", "-show_streams", "-show_format"])
        .arg(path)
        .output()
        .with_context(|| format!("running {}", ffprobe_path().display()))?;
    if !out.status.success() {
        bail!(
            "ffprobe failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let json: Value = serde_json::from_slice(&out.stdout).context("parsing ffprobe output")?;
    let streams = json["streams"].as_array().map(Vec::as_slice).unwrap_or(&[]);

    // Cover art in audio files shows up as a video stream with the
    // `attached_pic` disposition; it is not video.
    let video = streams.iter().find(|s| {
        s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64() != Some(1)
    });
    let has_audio = streams.iter().any(|s| s["codec_type"] == "audio");
    if video.is_none() && !has_audio {
        bail!("{} has no audio or video stream", path.display());
    }

    let duration_seconds = num(&json["format"]["duration"])
        .or_else(|| {
            streams
                .iter()
                .filter_map(|s| num(&s["duration"]))
                .reduce(f64::max)
        })
        .filter(|d| *d > 0.0);

    let mut info = MediaInfo {
        path: path.to_path_buf(),
        kind: if video.is_some() { MediaKind::Video } else { MediaKind::Audio },
        duration_seconds,
        has_video: video.is_some(),
        has_audio,
        width: 0,
        height: 0,
        source_fps: None,
        has_alpha: false,
    };
    let mut details = VideoDetails { decoder: None, hdr: None };
    if let Some(v) = video {
        let (w, h) = display_size(v);
        info.width = w;
        info.height = h;
        info.source_fps = rate(&v["avg_frame_rate"]).or_else(|| rate(&v["r_frame_rate"]));
        details.hdr = v["color_transfer"].as_str().and_then(crate::hdr::Hdr::from_transfer);
        let pix_fmt = v["pix_fmt"].as_str().unwrap_or("");
        let vpx_alpha = ["alpha_mode", "ALPHA_MODE"]
            .iter()
            .any(|k| v["tags"][k].as_str() == Some("1"));
        info.has_alpha = pix_fmt_has_alpha(pix_fmt) || vpx_alpha;
        if vpx_alpha {
            details.decoder = match v["codec_name"].as_str() {
                Some("vp9") => Some("libvpx-vp9"),
                Some("vp8") => Some("libvpx"),
                _ => None,
            };
        }
    }
    Ok((info, details))
}

/// Pixel formats that carry an alpha channel (yuva420p, rgba, bgra, argb,
/// abgr, ya8, gbrap, rgba64le, …).
pub fn pix_fmt_has_alpha(pix_fmt: &str) -> bool {
    pix_fmt.starts_with("yuva")
        || pix_fmt.starts_with("ya")
        || pix_fmt.starts_with("gbrap")
        || ["rgba", "bgra", "argb", "abgr"].iter().any(|p| pix_fmt.contains(p))
}

fn display_size(v: &Value) -> (u32, u32) {
    let mut w = v["width"].as_u64().unwrap_or(0) as f64;
    let h = v["height"].as_u64().unwrap_or(0) as u32;
    if let Some((a, b)) = v["sample_aspect_ratio"].as_str().and_then(|s| s.split_once(':'))
        && let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>())
        && a > 0.0
        && b > 0.0
    {
        w = (w * a / b).round();
    }
    let w = w as u32;
    let rotation = v["side_data_list"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|sd| sd["rotation"].as_f64())
        .or_else(|| num(&v["tags"]["rotate"]))
        .unwrap_or(0.0);
    if (rotation.abs().round() as i64) % 180 == 90 { (h, w) } else { (w, h) }
}

/// Parses an ffprobe number that may be a JSON string or number.
fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

/// Parses an ffprobe rational like `30000/1001`; `0/0` gives `None`.
fn rate(v: &Value) -> Option<f64> {
    let (n, d) = v.as_str()?.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (n > 0.0 && d > 0.0).then(|| n / d)
}
