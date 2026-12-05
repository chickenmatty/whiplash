//! Still-image decoding and BGRA frame helpers.

use std::path::Path;

use anyhow::Context;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage, imageops};

use crate::VideoFrame;

/// Size that fits `w x h` inside `max_w x max_h`, preserving aspect ratio
/// and never upscaling. Both results are at least 1.
pub fn fit_size(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w.max(1), h.max(1));
    }
    let scale = (max_w.max(1) as f64 / w as f64)
        .min(max_h.max(1) as f64 / h as f64)
        .min(1.0);
    if scale >= 1.0 {
        return (w, h);
    }
    (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    )
}

/// Wraps raw BGRA bytes (ffmpeg `-pix_fmt bgra`) as a frame.
pub fn frame_from_bgra(width: u32, height: u32, bytes: Vec<u8>) -> VideoFrame {
    let image = RgbaImage::from_raw(width, height, bytes).expect("buffer is width*height*4");
    VideoFrame { width, height, image }
}

/// Converts an RGBA image to a BGRA frame by swapping R and B in place.
pub fn frame_from_rgba(mut image: RgbaImage) -> VideoFrame {
    for px in image.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    VideoFrame { width: image.width(), height: image.height(), image }
}

/// Decodes a still image (EXIF orientation applied, alpha preserved) and
/// fits it into `max_w x max_h`.
pub fn load_still(path: &Path, max_w: u32, max_h: u32) -> anyhow::Result<VideoFrame> {
    let mut decoder = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    let rgba = img.into_rgba8();
    let (w, h) = fit_size(rgba.width(), rgba.height(), max_w, max_h);
    let rgba = if (w, h) == rgba.dimensions() { rgba } else { resize_straight_alpha(rgba, w, h) };
    Ok(frame_from_rgba(rgba))
}

/// Resizes straight-alpha RGBA. Filtering is done on premultiplied colour so
/// the (often black) colour of fully transparent pixels does not bleed into
/// edges as a dark fringe.
fn resize_straight_alpha(mut img: RgbaImage, w: u32, h: u32) -> RgbaImage {
    let opaque = img.pixels().all(|p| p[3] == 255);
    if !opaque {
        for p in img.pixels_mut() {
            let a = p[3] as u32;
            for c in 0..3 {
                p[c] = ((p[c] as u32 * a + 127) / 255) as u8;
            }
        }
    }
    let mut out = imageops::resize(&img, w, h, imageops::FilterType::Triangle);
    if !opaque {
        for p in out.pixels_mut() {
            let a = p[3] as u32;
            for c in 0..3 {
                p[c] = (p[c] as u32 * 255 + a / 2).checked_div(a).map_or(0, |v| v.min(255) as u8);
            }
        }
    }
    out
}
