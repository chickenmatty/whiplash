//! Project settings: canvas size, frame rate and export encoding.
//!
//! Changing the frame rate re-times the whole document. Every clip keeps its
//! position and length *in seconds* as closely as the new frame grid allows:
//! clip edges and source in-points are rounded to the nearest new frame, then
//! fixed up so the timeline invariants still hold (clips keep their order,
//! never overlap, are at least one frame long and stay inside their source).

use serde::{Deserialize, Serialize};

use crate::time::{Frame, FrameRate};
use crate::timeline::{EditError, EditResult, Timeline};

/// Smallest and largest accepted canvas dimension.
pub const MIN_DIMENSION: u32 = 16;
pub const MAX_DIMENSION: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    /// H.264 / AVC (libx264). Plays everywhere.
    #[default]
    H264,
    /// H.265 / HEVC (libx265). Smaller files, slower to encode.
    H265,
    /// Apple ProRes 422 HQ (prores_ks). Large, edit-friendly, `.mov` only.
    ProRes,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::H265, VideoCodec::ProRes];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::H265 => "H.265 / HEVC",
            VideoCodec::ProRes => "ProRes 422 HQ",
        }
    }

    /// Container file extension for this codec.
    pub fn extension(self) -> &'static str {
        match self {
            VideoCodec::ProRes => "mov",
            _ => "mp4",
        }
    }
}

/// Quality preset. Maps to a CRF for H.264/H.265; ProRes ignores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    /// Visually lossless (CRF 18).
    #[default]
    High,
    /// Good quality, smaller files (CRF 23).
    Medium,
    /// Drafts and previews (CRF 28).
    Low,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::High, Quality::Medium, Quality::Low];

    pub fn label(self) -> &'static str {
        match self {
            Quality::High => "High",
            Quality::Medium => "Medium",
            Quality::Low => "Low",
        }
    }

    pub fn crf(self) -> u8 {
        match self {
            Quality::High => 18,
            Quality::Medium => 23,
            Quality::Low => 28,
        }
    }
}

/// How the project is encoded on export. The default (H.264, high quality,
/// AAC 192 kb/s in MP4) is the right choice for almost everything, so most
/// users never need to touch this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Encoding {
    #[serde(default)]
    pub video_codec: VideoCodec,
    #[serde(default)]
    pub quality: Quality,
    /// AAC bitrate in kb/s (ProRes exports use uncompressed PCM audio).
    #[serde(default = "default_audio_kbps")]
    pub audio_bitrate_kbps: u32,
}

fn default_audio_kbps() -> u32 {
    192
}

impl Default for Encoding {
    fn default() -> Self {
        Self { video_codec: VideoCodec::H264, quality: Quality::High, audio_bitrate_kbps: 192 }
    }
}

impl Encoding {
    pub const AUDIO_BITRATES: [u32; 4] = [128, 192, 256, 320];

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// One-line description, e.g. `H.264 · High (CRF 18) · AAC 192 kb/s · .mp4`.
    pub fn summary(&self) -> String {
        match self.video_codec {
            VideoCodec::ProRes => format!("{} · PCM audio · .mov", self.video_codec.label()),
            c => format!(
                "{} · {} (CRF {}) · AAC {} kb/s · .{}",
                c.label(),
                self.quality.label(),
                self.quality.crf(),
                self.audio_bitrate_kbps,
                c.extension()
            ),
        }
    }

    /// ffmpeg output arguments (codec options only, no inputs or filters).
    pub fn ffmpeg_args(&self) -> Vec<String> {
        let s = |v: &str| v.to_string();
        let mut a = Vec::new();
        match self.video_codec {
            VideoCodec::H264 => a.extend([
                s("-c:v"), s("libx264"), s("-preset"), s("medium"),
                s("-crf"), self.quality.crf().to_string(), s("-pix_fmt"), s("yuv420p"),
                s("-movflags"), s("+faststart"),
            ]),
            VideoCodec::H265 => a.extend([
                s("-c:v"), s("libx265"), s("-preset"), s("medium"),
                s("-crf"), self.quality.crf().to_string(), s("-pix_fmt"), s("yuv420p"),
                s("-tag:v"), s("hvc1"), s("-movflags"), s("+faststart"),
            ]),
            VideoCodec::ProRes => a.extend([
                s("-c:v"), s("prores_ks"), s("-profile:v"), s("3"), s("-pix_fmt"), s("yuv422p10le"),
            ]),
        }
        match self.video_codec {
            VideoCodec::ProRes => a.extend([s("-c:a"), s("pcm_s16le")]),
            _ => a.extend([s("-c:a"), s("aac"), s("-b:a"), format!("{}k", self.audio_bitrate_kbps)]),
        }
        a
    }
}

/// A partial settings change; `None` fields are left as they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<FrameRate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
}

/// Common frame rates offered by the UI.
pub const FRAME_RATE_PRESETS: [FrameRate; 8] = [
    FrameRate::new(24000, 1001),
    FrameRate::new(24, 1),
    FrameRate::new(25, 1),
    FrameRate::new(30000, 1001),
    FrameRate::new(30, 1),
    FrameRate::new(50, 1),
    FrameRate::new(60000, 1001),
    FrameRate::new(60, 1),
];

fn check_dimension(name: &str, v: u32) -> EditResult<()> {
    if !(MIN_DIMENSION..=MAX_DIMENSION).contains(&v) {
        return Err(EditError::Invalid(format!(
            "{name} must be between {MIN_DIMENSION} and {MAX_DIMENSION} pixels"
        )));
    }
    if v % 2 != 0 {
        return Err(EditError::Invalid(format!("{name} must be an even number (needed by H.264/H.265)")));
    }
    Ok(())
}

impl Timeline {
    /// Applies a settings change atomically (validates everything first).
    pub fn apply_settings(&mut self, change: SettingsChange) -> EditResult<()> {
        if let Some(w) = change.width {
            check_dimension("width", w)?;
        }
        if let Some(h) = change.height {
            check_dimension("height", h)?;
        }
        if let Some(r) = change.frame_rate {
            if r.num == 0 || r.den == 0 || r.as_f64() < 1.0 || r.as_f64() > 240.0 {
                return Err(EditError::Invalid("frame rate must be between 1 and 240 fps".into()));
            }
        }
        let mut next = self.clone();
        if let Some(w) = change.width {
            next.width = w;
        }
        if let Some(h) = change.height {
            next.height = h;
        }
        if let Some(e) = change.encoding {
            next.encoding = e;
        }
        if let Some(r) = change.frame_rate {
            next.retime(r)?;
        }
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// Converts every frame value in the document to a new frame rate.
    fn retime(&mut self, new: FrameRate) -> EditResult<()> {
        let old = self.frame_rate;
        if old == new {
            return Ok(());
        }
        let conv = |f: Frame| new.seconds_to_frame_round(old.frame_to_seconds(f));
        // Media lengths at the new rate, looked up before borrowing tracks.
        self.frame_rate = new;
        let avail: Vec<(crate::MediaId, Option<Frame>)> =
            self.media.iter().map(|m| (m.id, self.media_frames(m.id).ok().flatten())).collect();
        let avail_of = |id| avail.iter().find(|(m, _)| *m == id).and_then(|(_, a)| *a);
        for track in &mut self.tracks {
            let mut prev_end: Frame = 0;
            for clip in &mut track.clips {
                let mut start = conv(clip.start).max(prev_end);
                let end = conv(clip.end());
                let mut source_in = conv(clip.source_in).max(0);
                let mut duration = (end - start).max(1);
                if let Some(a) = avail_of(clip.media) {
                    if a < 1 {
                        return Err(EditError::EmptyMedia);
                    }
                    source_in = source_in.min(a - 1);
                    duration = duration.min(a - source_in).max(1);
                }
                start = start.max(0);
                clip.start = start;
                clip.duration = duration;
                clip.source_in = source_in;
                prev_end = start + duration;
            }
        }
        Ok(())
    }
}

/// Converts a playhead (or any frame position) between rates.
pub fn convert_frame(f: Frame, from: FrameRate, to: FrameRate) -> Frame {
    to.seconds_to_frame_round(from.frame_to_seconds(f))
}
