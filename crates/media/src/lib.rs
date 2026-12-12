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

mod audio;
mod cache;
pub mod color;
mod export;
mod ffmpeg;
mod frames;
mod hdr;
mod probe;
mod proxy;
mod still;
mod thumbs;

pub use export::{
    AUDIO_RATE, Context as ExportContext, Limits as ExportLimits, MAX_AUDIO_INPUTS, MAX_VIDEO_INPUTS, Pass as ExportPass,
    Plan as ExportPlan, export, export_with, kill_running_exports, plan as export_plan, plan_window as export_window_plan,
    windows as export_windows,
};
pub use ffmpeg::{ffmpeg_path, ffprobe_path};
pub use hdr::{Hdr, detect as detect_hdr};
pub use frames::{FRAME_CACHE_BYTES, READ_AHEAD_S, STREAM_WINDOW_S};
pub use probe::{has_image_extension, is_image};
pub use proxy::{PROXY_DIR, generate_proxy, proxy_path};
pub use still::fit_size;
pub use thumbs::{THUMB_QUANTUM_S, WAVEFORM_RATE};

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
///
/// For video, `width`/`height` are the display size (sample aspect ratio
/// and rotation metadata applied), which is also the size of decoded frames
/// before fitting. `duration_seconds` comes from the container, falling back
/// to the longest stream.
pub fn probe(path: &Path) -> anyhow::Result<MediaInfo> {
    probe::probe(path)
}

/// Callback invoked from a background thread when new data is ready.
pub type ReadyCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// Serves video and image frames for the preview, with an LRU cache.
///
/// Internals: one background thread per video source owning a streaming
/// ffmpeg decoder, one thread for stills, a [`FRAME_CACHE_BYTES`] LRU.
/// Frame `N` is the latest source frame whose timestamp is at or before
/// `frame_rate.frame_to_seconds(N)`, identical whether reached by seeking
/// or by sequential playback. Requests past the end of a source are clamped
/// to its last frame. Dropping the server kills its ffmpeg processes.
pub struct FrameServer {
    inner: frames::Server,
}

impl FrameServer {
    /// `max_width`/`max_height`: frames are scaled down (aspect preserved)
    /// to fit this box. `frame_rate` is the project rate: `source_frame`
    /// arguments are in project frames (seconds = frame_rate.frame_to_seconds).
    pub fn new(frame_rate: FrameRate, max_width: u32, max_height: u32, on_ready: ReadyCallback) -> Self {
        Self { inner: frames::Server::new(frame_rate, max_width, max_height, on_ready) }
    }

    /// Non-blocking. Returns the exact frame if cached; otherwise schedules
    /// a decode and returns the closest previously-decoded frame of the same
    /// source (or `None`). Sequential requests (playback) must be served by
    /// a streaming decoder, not by re-seeking per frame.
    pub fn video_frame(&self, path: &Path, source_frame: Frame) -> Option<Arc<VideoFrame>> {
        self.inner.video_frame(path, source_frame)
    }

    /// Non-blocking. Returns the frame only if exactly that frame (after
    /// clamping to the source's last frame) is cached; schedules nothing.
    /// Useful to tell a placeholder from the real frame, and for tests.
    pub fn cached_video_frame(&self, path: &Path, source_frame: Frame) -> Option<Arc<VideoFrame>> {
        self.inner.cached_video_frame(path, source_frame)
    }

    /// Non-blocking. Decoded still image (alpha preserved), fitted to the
    /// max box.
    pub fn image(&self, path: &Path) -> Option<Arc<VideoFrame>> {
        self.inner.image(path)
    }

    /// Non-blocking, low priority. Starts decoding `source_frame` so it is
    /// ready when playback reaches it (e.g. the first frame of the next
    /// clip). Unlike `video_frame` it doesn't replace the pending request or
    /// move a source's playback position; a source that is playing only
    /// prefetches frames its stream reaches by reading forward. Image paths
    /// queue the still.
    pub fn prefetch(&self, path: &Path, source_frame: Frame) {
        self.inner.prefetch(path, source_frame)
    }

    /// Tells the server playback is running (enables read-ahead) or paused.
    pub fn set_playing(&self, playing: bool) {
        self.inner.set_playing(playing)
    }
}

/// Small thumbnails for the timeline (filmstrip) and audio waveforms.
///
/// Thumbnails are quantized to [`THUMB_QUANTUM_S`] and produced by a small
/// worker pool (newest request first, deduplicated, failures remembered).
/// Waveforms decode each source's audio once (mono, [`WAVEFORM_RATE`] Hz).
pub struct Thumbnailer {
    inner: thumbs::Thumbs,
}

impl Thumbnailer {
    /// `height`: thumbnail height in pixels (width follows aspect ratio).
    pub fn new(height: u32, on_ready: ReadyCallback) -> Self {
        Self { inner: thumbs::Thumbs::new(height, on_ready) }
    }

    /// Non-blocking thumbnail of the video/image at `seconds` into the source.
    /// Implementations may quantize `seconds` for caching.
    pub fn thumbnail(&self, path: &Path, seconds: f64) -> Option<Arc<VideoFrame>> {
        self.inner.thumbnail(path, seconds)
    }

    /// Non-blocking thumbnail of the exact source frame at `seconds`
    /// (no quantization). Use for frame-level timeline zoom.
    pub fn thumbnail_exact(&self, path: &Path, seconds: f64) -> Option<Arc<VideoFrame>> {
        self.inner.thumbnail_exact(path, seconds)
    }

    /// Non-blocking waveform: peak amplitude (0..=1) per bucket, where bucket
    /// `i` covers source seconds `[i, i+1) * seconds_per_bucket`. Covers the
    /// whole source. Returns `None` until computed, and permanently for
    /// sources without audio.
    pub fn waveform(&self, path: &Path, seconds_per_bucket: f64) -> Option<Arc<Vec<f32>>> {
        self.inner.waveform(path, seconds_per_bucket)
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
///
/// The cpal stream lives on its own thread (it is `!Send` on macOS); this
/// handle is cheap to call from the UI thread. Sources are decoded in the
/// background to f32 PCM at the device rate and cached by path for the
/// engine's lifetime (about 23 MB per minute of stereo 48 kHz).
pub struct AudioEngine {
    inner: audio::Engine,
}

impl AudioEngine {
    /// Fails if there is no output device; the app must keep working
    /// (silently) in that case.
    pub fn new(on_ready: ReadyCallback) -> anyhow::Result<Self> {
        Ok(Self { inner: audio::Engine::new(on_ready)? })
    }

    /// Starts playing the mix of `segments` from timeline time `from_s`.
    /// Replaces whatever was playing. Sources not yet decoded are decoded in
    /// the background and join the mix (in sync) once ready.
    pub fn play(&self, segments: Vec<AudioSegment>, from_s: f64) {
        self.inner.play(segments, from_s)
    }

    /// Silences playback; [`AudioEngine::position_s`] returns `None` after.
    pub fn stop(&self) {
        self.inner.stop()
    }

    /// Current playback position in timeline seconds, if playing. The UI
    /// uses this as the master clock while playing.
    ///
    /// Driven by the count of samples handed to the device, interpolated
    /// between audio callbacks; smooth and monotonic within one `play`.
    pub fn position_s(&self) -> Option<f64> {
        self.inner.position_s()
    }

    /// Pre-decode a source so later playback starts instantly.
    pub fn preload(&self, path: &Path) {
        self.inner.preload(path)
    }

    /// Output sample rate of the device (Hz).
    pub fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    /// Output channel count of the device.
    pub fn channels(&self) -> u16 {
        self.inner.channels()
    }
}
