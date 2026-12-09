//! HDR sources (HLG, PQ) and their tone mapping to SDR BT.709.
//!
//! Everything the editor shows or renders is SDR BT.709. An HDR source
//! decoded without conversion looks flat and desaturated, because its signal
//! is BT.2020 with an HLG/PQ transfer. [`Hdr::tonemap_filter`] converts it:
//! linearise (`zscale`), BT.2020 → BT.709 primaries, compress the highlights
//! with `tonemap`, then re-encode with the BT.709 transfer and matrix. It
//! must come *after* scaling to the output size, because it works in 32-bit
//! float and is slow at 4K.
//!
//! Detection reads the video stream's `color_transfer` tag, so it works for
//! any project file, including ones imported before this existed. The
//! preview decoder and thumbnails use the same filter as the export.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::SystemTime;

use crate::ffmpeg::ffprobe_path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hdr {
    /// Hybrid Log-Gamma (`arib-std-b67`): iPhone, Sony, most broadcast HDR.
    Hlg,
    /// Perceptual Quantizer (`smpte2084`): HDR10, Dolby Vision base layer.
    Pq,
}

impl Hdr {
    /// The HDR kind for an ffprobe `color_transfer` value.
    pub fn from_transfer(transfer: &str) -> Option<Hdr> {
        match transfer {
            "arib-std-b67" => Some(Hdr::Hlg),
            "smpte2084" => Some(Hdr::Pq),
            _ => None,
        }
    }

    /// Filters that turn this HDR picture into 8-bit SDR BT.709 4:2:0.
    ///
    /// Nominal peak 100 nits and `mobius` (HLG) / `hable` (PQ) were picked by
    /// eye on real HLG footage: other peaks came out too dark or clipped.
    pub fn tonemap_filter(self) -> &'static str {
        match self {
            Hdr::Hlg => {
                "zscale=tin=arib-std-b67:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                 tonemap=tonemap=mobius:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
            }
            Hdr::Pq => {
                "zscale=tin=smpte2084:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                 tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
            }
        }
    }
}

/// How a video source encodes colour, as far as the export cares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colorimetry {
    pub hdr: Option<Hdr>,
    /// `zscale` name of a non-BT.709 YUV matrix (`470bg`, `170m`, …).
    pub matrix: Option<&'static str>,
    /// Full-range ("JPEG") YUV, e.g. `yuvj420p` camcorder files.
    pub full_range: bool,
}

impl Colorimetry {
    /// Reads ffprobe's `color_transfer`, `color_space`, `color_range`,
    /// `pix_fmt` and `height` of a video stream. Untagged material is taken
    /// as BT.709 unless it is standard definition (576 lines or fewer), as
    /// players do.
    pub fn from_tags(transfer: &str, space: &str, range: &str, pix_fmt: &str, height: u32) -> Self {
        let matrix = match space {
            "bt470bg" => Some("470bg"),
            "smpte170m" => Some("170m"),
            "smpte240m" => Some("240m"),
            "fcc" => Some("fcc"),
            "unknown" | "unspecified" | "" if height > 0 && height <= 576 => Some("470bg"),
            _ => None,
        };
        Self {
            hdr: Hdr::from_transfer(transfer),
            matrix,
            full_range: range == "pc" || pix_fmt.starts_with("yuvj"),
        }
    }

    /// Filter that converts this (non-HDR) YUV source to BT.709 limited
    /// range, or `None` if it already is. Needed because the export hands
    /// raw frames from one ffmpeg to another, and raw frames carry no colour
    /// tags: every clip must already be BT.709 when it gets there.
    pub fn to_bt709_filter(&self) -> Option<String> {
        if self.hdr.is_some() || (self.matrix.is_none() && !self.full_range) {
            return None;
        }
        Some(format!(
            "zscale=rin={}:min={}:pin=709:tin=709:r=limited:m=709:p=709:t=709",
            if self.full_range { "full" } else { "limited" },
            self.matrix.unwrap_or("709"),
        ))
    }
}

type Key = (PathBuf, Option<SystemTime>, u64);

/// Colour description of the first video stream of `path` (default for
/// stills, audio and unreadable files). Runs `ffprobe` once per file version
/// (the answer is cached by path, size and modification time), so it is
/// cheap to call repeatedly but must not run on the UI thread the first time.
pub fn probe_color(path: &Path) -> Colorimetry {
    static CACHE: Mutex<Option<HashMap<Key, Colorimetry>>> = Mutex::new(None);
    let Ok(meta) = std::fs::metadata(path) else { return Colorimetry::default() };
    let key: Key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    if let Some(found) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return *found;
    }
    let out = Command::new(ffprobe_path())
        .args(["-v", "error", "-select_streams", "v:0", "-of", "json"])
        .args(["-show_entries", "stream=color_transfer,color_space,color_range,pix_fmt,height"])
        .arg(path)
        .output();
    let found = match out {
        Ok(out) => {
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
            match json["streams"].get(0) {
                Some(s) => {
                    let text = |k: &str| s[k].as_str().unwrap_or("");
                    let height = s["height"].as_u64().unwrap_or(0) as u32;
                    Colorimetry::from_tags(text("color_transfer"), text("color_space"), text("color_range"), text("pix_fmt"), height)
                }
                None => Colorimetry::default(),
            }
        }
        Err(_) => Colorimetry::default(),
    };
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, found);
    found
}

/// `Hdr` of the first video stream of `path`, or `None` for SDR, stills,
/// audio and unreadable files. See [`probe_color`].
pub fn detect(path: &Path) -> Option<Hdr> {
    probe_color(path).hdr
}

#[cfg(test)]
mod tests {
    use super::Hdr;

    #[test]
    fn colorimetry_from_tags() {
        use super::Colorimetry;
        // 4K camera: BT.709 limited, nothing to do.
        let c = Colorimetry::from_tags("iec61966-2-4", "bt709", "tv", "yuv420p", 2160);
        assert_eq!((c.hdr, c.matrix, c.full_range, c.to_bt709_filter()), (None, None, false, None));
        // Camcorder: JPEG range and BT.601.
        let c = Colorimetry::from_tags("unknown", "bt470bg", "pc", "yuvj420p", 480);
        assert!(c.full_range && c.matrix == Some("470bg"));
        assert_eq!(c.to_bt709_filter().unwrap(), "zscale=rin=full:min=470bg:pin=709:tin=709:r=limited:m=709:p=709:t=709");
        // Untagged SD is BT.601, untagged HD is BT.709.
        assert_eq!(Colorimetry::from_tags("unknown", "unknown", "tv", "yuv420p", 480).matrix, Some("470bg"));
        assert_eq!(Colorimetry::from_tags("unknown", "unknown", "tv", "yuv420p", 1080).matrix, None);
        // HDR is tone mapped instead, never converted here.
        let c = Colorimetry::from_tags("arib-std-b67", "bt2020nc", "tv", "yuv420p10le", 1080);
        assert_eq!(c.hdr, Some(super::Hdr::Hlg));
        assert_eq!(c.to_bt709_filter(), None);
    }

    #[test]
    fn transfers() {
        assert_eq!(Hdr::from_transfer("arib-std-b67"), Some(Hdr::Hlg));
        assert_eq!(Hdr::from_transfer("smpte2084"), Some(Hdr::Pq));
        assert_eq!(Hdr::from_transfer("bt709"), None);
        assert_eq!(Hdr::from_transfer("unknown"), None);
        assert_eq!(Hdr::from_transfer(""), None);
    }
}
