//! Applying colour corrections to pixels: 8-bit preview frames here, and
//! `.cube` LUT files for the export (see `export.rs`). The maths lives in
//! `timeline::color`, so both evaluate the same functions.

use std::path::{Path, PathBuf};

use timeline::ColorCorrection;
use timeline::color::{Grade, chain_key, cube_lut};

use crate::VideoFrame;

/// Edge length of the export's 3D LUTs. 33 points per axis, interpolated
/// tetrahedrally by ffmpeg, stays within one 8-bit level of the exact maths
/// for smooth corrections.
pub const LUT_SIZE: usize = 33;

/// Frames smaller than this many pixels are graded on the calling thread.
const PARALLEL_MIN_PIXELS: usize = 64 * 1024;

/// `frame` with `chain` applied (innermost first). Alpha is kept as is.
/// CPU only and allocation-free apart from the result; large frames are
/// split across threads.
pub fn grade_frame(frame: &VideoFrame, chain: &[&ColorCorrection]) -> VideoFrame {
    let grades: Vec<Grade> = chain.iter().map(|c| Grade::new(c)).collect();
    let mut image = frame.image.clone();
    let bytes: &mut [u8] = &mut image;
    let pixels = bytes.len() / 4;
    let threads = if pixels < PARALLEL_MIN_PIXELS {
        1
    } else {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8)
    };
    let chunk = pixels.div_ceil(threads).max(1) * 4;
    if threads == 1 {
        grade_bgra(bytes, &grades);
    } else {
        std::thread::scope(|s| {
            for part in bytes.chunks_mut(chunk) {
                let grades = &grades;
                s.spawn(move || grade_bgra(part, grades));
            }
        });
    }
    VideoFrame { width: frame.width, height: frame.height, image }
}

fn grade_bgra(bytes: &mut [u8], grades: &[Grade]) {
    // One correction with only the tone stage is a plain per-channel table.
    if let [g] = grades
        && g.matrix.is_none()
        && g.ranges.is_empty()
        && g.lightness == 0.0
    {
        let table: [[u8; 256]; 3] = std::array::from_fn(|ch| std::array::from_fn(|i| timeline::color::to_u8(g.tone[ch][i])));
        for px in bytes.chunks_exact_mut(4) {
            px[0] = table[2][px[0] as usize];
            px[1] = table[1][px[1] as usize];
            px[2] = table[0][px[2] as usize];
        }
        return;
    }
    for px in bytes.chunks_exact_mut(4) {
        let (mut r, mut g, mut b) = (px[2], px[1], px[0]);
        for grade in grades {
            [r, g, b] = grade.eval_u8(r, g, b);
        }
        px[0] = b;
        px[1] = g;
        px[2] = r;
    }
}

/// File name of the LUT for `chain` inside `dir`.
pub fn lut_path(dir: &Path, chain: &[&ColorCorrection]) -> PathBuf {
    dir.join(format!("grade-{:016x}.cube", chain_key(chain)))
}

/// Writes the LUT for `chain` to [`lut_path`] unless it is already there.
pub fn write_lut(dir: &Path, chain: &[&ColorCorrection]) -> std::io::Result<PathBuf> {
    let path = lut_path(dir, chain);
    if !path.exists() {
        let grades: Vec<Grade> = chain.iter().map(|c| Grade::new(c)).collect();
        std::fs::write(&path, cube_lut(&grades, LUT_SIZE))?;
    }
    Ok(path)
}
