//! Media I/O for the video editor: probing, video frame decoding, image
//! loading, thumbnails, waveforms and audio playback.
//!
//! Decoding shells out to the `ffmpeg`/`ffprobe` binaries (found on `PATH`,
//! or via `$FFMPEG` / `$FFPROBE`). Still images are decoded in-process with
//! the `image` crate so alpha is preserved exactly.
//!
//! ## Pixel format contract
//! Every [`VideoFrame`] is **BGRA8, straight (non-premultiplied) alpha**,
//! row-major, `stride == width * 4`. This is exactly what
//! `gpui::RenderImage` expects, so the UI can wrap frames without
//! conversion.
//!
//! ## Threading contract
//! All decoding happens on background threads. Methods on
//! [`FrameServer`] and [`AudioEngine`] never block on I/O; they return what
//! is cached and schedule the rest, calling the `on_ready` callback (from a
//! background thread) when new data is available.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use timeline::{Frame, FrameRate, MediaInfo};

/// A decoded picture in BGRA8 straight alpha. Shared via `Arc`.
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// BGRA8 bytes, len == width * height * 4. Wrapped in `image::RgbaImage`
    /// (the buffer type `gpui::RenderImage` takes); the *bytes* are BGRA.
    pub image: image::RgbaImage,
}

/// Probes a file. Images (png, jpg, webp, gif, bmp, tiff…) → `MediaKind::Image`
/// with `has_alpha` from the decoded color type; anything with a video
/// stream → `Video` (with `has_audio` if it also has audio); audio-only →
/// `Audio`. Blocking; call from a background thread for large files.
pub fn probe(path: &Path) -> anyhow::Result<MediaInfo> {
    let _ = path;
    todo!("media agent")
}

/// Callback invoked from a background thread when new data is ready.
pub type ReadyCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// Serves video and image frames for the preview, with an LRU cache.
pub struct FrameServer {
    _private: (),
}

impl FrameServer {
    /// `max_width`/`max_height`: frames are scaled down (aspect preserved)
    /// to fit this box. `frame_rate` is the project rate: `source_frame`
    /// arguments are in project frames (seconds = frame_rate.frame_to_seconds).
    pub fn new(frame_rate: FrameRate, max_width: u32, max_height: u32, on_ready: ReadyCallback) -> Self {
        let _ = (frame_rate, max_width, max_height, on_ready);
        todo!("media agent")
    }

    /// Non-blocking. Returns the exact frame if cached; otherwise schedules
    /// a decode and returns the closest previously-decoded frame of the same
    /// source (or `None`). Sequential requests (playback) must be served by
    /// a streaming decoder, not by re-seeking per frame.
    pub fn video_frame(&self, path: &Path, source_frame: Frame) -> Option<Arc<VideoFrame>> {
        let _ = (path, source_frame);
        todo!("media agent")
    }

    /// Non-blocking. Decoded still image (alpha preserved), fitted to the
    /// max box.
    pub fn image(&self, path: &Path) -> Option<Arc<VideoFrame>> {
        let _ = path;
        todo!("media agent")
    }

    /// Tells the server playback is running (enables read-ahead) or paused.
    pub fn set_playing(&self, playing: bool) {
        let _ = playing;
        todo!("media agent")
    }
}

/// Small thumbnails for the timeline (filmstrip) and audio waveforms.
pub struct Thumbnailer {
    _private: (),
}

impl Thumbnailer {
    /// `height`: thumbnail height in pixels (width follows aspect ratio).
    pub fn new(height: u32, on_ready: ReadyCallback) -> Self {
        let _ = (height, on_ready);
        todo!("media agent")
    }

    /// Non-blocking thumbnail of the video/image at `seconds` into the source.
    /// Implementations may quantize `seconds` for caching.
    pub fn thumbnail(&self, path: &Path, seconds: f64) -> Option<Arc<VideoFrame>> {
        let _ = (path, seconds);
        todo!("media agent")
    }

    /// Non-blocking waveform: peak amplitude (0..=1) per bucket, where bucket
    /// `i` covers source seconds `[i, i+1) * seconds_per_bucket`. Covers the
    /// whole source. Returns `None` until computed.
    pub fn waveform(&self, path: &Path, seconds_per_bucket: f64) -> Option<Arc<Vec<f32>>> {
        let _ = (path, seconds_per_bucket);
        todo!("media agent")
    }
}

/// One audio region to play: `duration_s` seconds of `path` starting at
/// `source_in_s`, placed at `timeline_start_s` on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSegment {
    pub path: PathBuf,
    pub timeline_start_s: f64,
    pub source_in_s: f64,
    pub duration_s: f64,
    pub gain: f32,
}

/// Mixes and plays audio segments on the default output device.
pub struct AudioEngine {
    _private: (),
}

impl AudioEngine {
    /// Fails if there is no output device; the app must keep working
    /// (silently) in that case.
    pub fn new(on_ready: ReadyCallback) -> anyhow::Result<Self> {
        let _ = on_ready;
        todo!("media agent")
    }

    /// Starts playing the mix of `segments` from timeline time `from_s`.
    /// Replaces whatever was playing. Sources not yet decoded are decoded in
    /// the background and join the mix (in sync) once ready.
    pub fn play(&self, segments: Vec<AudioSegment>, from_s: f64) {
        let _ = (segments, from_s);
        todo!("media agent")
    }

    pub fn stop(&self) {
        todo!("media agent")
    }

    /// Current playback position in timeline seconds, if playing. The UI
    /// uses this as the master clock while playing.
    pub fn position_s(&self) -> Option<f64> {
        todo!("media agent")
    }

    /// Pre-decode a source so later playback starts instantly.
    pub fn preload(&self, path: &Path) {
        let _ = path;
        todo!("media agent")
    }
}
