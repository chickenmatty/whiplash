//! Plain data types of the timeline. These are serialized as-is into project
//! files and into the control protocol's state dumps.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::time::{Frame, FrameRate};

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u64);

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

id_type!(MediaId);
id_type!(TrackId);
id_type!(ClipId);

/// What a media file contains.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    /// Has a video stream (and possibly audio).
    Video,
    /// Audio only.
    Audio,
    /// A still image (may have alpha). Has no intrinsic duration.
    Image,
}

/// Probed facts about a source file. Produced by the `media` crate, stored in
/// the project so the timeline can validate trims without touching disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub kind: MediaKind,
    /// Source duration in seconds. `None` for still images.
    pub duration_seconds: Option<f64>,
    pub has_video: bool,
    pub has_audio: bool,
    /// Pixel size of the video/image (0 for audio-only).
    pub width: u32,
    pub height: u32,
    /// Native frame rate of a video stream, if any.
    pub source_fps: Option<f64>,
    /// Whether the visual stream carries an alpha channel.
    pub has_alpha: bool,
}

/// A media file registered in the project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub id: MediaId,
    pub name: String,
    pub info: MediaInfo,
    /// Smaller copy used for preview and thumbnails. Playback falls back to
    /// `info.path` whenever the proxy file does not exist (e.g. deleted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Proxy>,
}

/// A proxy (low-resolution, edit-friendly) version of a video source. It has
/// the same frames and timing as the original, only smaller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proxy {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Requested proxy size: a fraction of the source (`{"scale":0.5}`) or a
/// target height in pixels with the width following the aspect ratio
/// (`{"height":540}`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxySize {
    Scale(f64),
    Height(u32),
}

impl ProxySize {
    /// Proxy dimensions for a `width x height` source: even numbers, at
    /// least 16 px, never larger than the source. `None` if the request is
    /// not sensible (non-positive scale, zero height, unknown source size).
    pub fn dimensions(self, width: u32, height: u32) -> Option<(u32, u32)> {
        if width == 0 || height == 0 {
            return None;
        }
        let s = match self {
            ProxySize::Scale(s) if s.is_finite() && s > 0.0 => s.min(1.0),
            ProxySize::Height(h) if h > 0 => (h as f64 / height as f64).min(1.0),
            _ => return None,
        };
        let even = |v: f64| (((v / 2.0).round() as u32) * 2).max(16);
        Some((even(width as f64 * s).min(width), even(height as f64 * s).min(height)))
    }
}

/// The kind of a clip on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipKind {
    /// Video frames. If `Clip::linked_audio` is set the clip also plays the
    /// source's audio, in perfect sync (they are literally the same clip).
    Video,
    /// Audio only (an audio file, or audio separated from a video clip).
    Audio,
    /// A still image held for the clip's duration.
    Image,
}

/// A clip: a window `[source_in, source_in + duration)` of a media source,
/// placed at `[start, start + duration)` on a track. All values are frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub media: MediaId,
    pub kind: ClipKind,
    pub name: String,
    /// Timeline position of the first frame.
    pub start: Frame,
    /// Length in frames, always >= 1.
    pub duration: Frame,
    /// Offset into the source in frames (always 0 for images).
    pub source_in: Frame,
    /// For `ClipKind::Video`: the source audio is linked into this clip.
    #[serde(default)]
    pub linked_audio: bool,
}

impl Clip {
    /// Exclusive end frame.
    pub fn end(&self) -> Frame {
        self.start + self.duration
    }

    /// True if `frame` is inside `[start, end)`.
    pub fn contains(&self, frame: Frame) -> bool {
        frame >= self.start && frame < self.end()
    }

    /// True if this clip produces audio when played.
    pub fn has_audio(&self) -> bool {
        match self.kind {
            ClipKind::Audio => true,
            ClipKind::Video => self.linked_audio,
            ClipKind::Image => false,
        }
    }

    /// True if this clip produces a picture when played.
    pub fn has_picture(&self) -> bool {
        matches!(self.kind, ClipKind::Video | ClipKind::Image)
    }

    /// Source frame index (in project frames) shown at timeline `frame`.
    pub fn source_frame_at(&self, frame: Frame) -> Frame {
        self.source_in + (frame - self.start)
    }

    /// Source time in seconds at timeline `frame`.
    pub fn source_seconds_at(&self, frame: Frame, rate: FrameRate) -> f64 {
        rate.frame_to_seconds(self.source_frame_at(frame))
    }
}

/// A track holds non-overlapping clips sorted by `start`. Tracks are generic:
/// any clip kind can live on any track. In the UI and in compositing, track
/// index 0 is the top-most layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub hidden: bool,
    /// Invariant: sorted by `start`, pairwise non-overlapping.
    pub clips: Vec<Clip>,
}

impl Track {
    pub fn end(&self) -> Frame {
        self.clips.last().map(|c| c.end()).unwrap_or(0)
    }
}

/// An empty region `[start, end)` on a track that lies before a clip. Gaps
/// are either between two clips or between frame 0 and the first clip. The
/// empty space after the last clip is not a gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub track: TrackId,
    pub start: Frame,
    pub end: Frame,
}

impl Gap {
    pub fn len(&self) -> Frame {
        self.end - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.len() <= 0
    }
    pub fn contains(&self, frame: Frame) -> bool {
        frame >= self.start && frame < self.end
    }
}
