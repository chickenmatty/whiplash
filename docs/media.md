# Media

`crates/media` does all file I/O and decoding. It shells out to
`ffmpeg`/`ffprobe` (found on `PATH`, or set with `$FFMPEG` / `$FFPROBE`) and
decodes still images in-process with the `image` crate.

| Module | Responsibility |
|---|---|
| `probe.rs` | `probe(path) -> MediaInfo` |
| `frames.rs` | `FrameServer`: preview frames with streaming decoders |
| `thumbs.rs` | `Thumbnailer`: filmstrip thumbnails and waveform peaks |
| `audio.rs` | `AudioEngine`: cpal output, mixing, master clock |
| `proxy.rs` | `generate_proxy`, `proxy_path`: proxy encoding |
| `still.rs` | Still-image loading and fitting |
| `cache.rs` | Byte-bounded LRU cache |
| `ffmpeg.rs` | Process spawning, binary lookup, child cleanup |

## Contracts

* **Pixels:** every `VideoFrame` is **BGRA8, straight (non-premultiplied)
  alpha**, `stride = width * 4`, stored in an `image::RgbaImage` buffer. This
  is what `gpui::RenderImage` expects, so the UI wraps frames without
  conversion.
* **Threading:** public methods never block on I/O. They return what's
  cached (or the nearest cached frame), schedule the rest on background
  threads, and call the `on_ready` callback when new data arrives.
* **Time:** `FrameServer` takes source positions in *project frames* and
  converts them with the project `FrameRate`.

## Probing

* Stills are recognised by extension or header sniffing, then decoded with
  `image`; `has_alpha` comes from the decoded colour type. (ffprobe reports
  PNGs as video streams, so stills are checked first.)
* Everything else goes through ffprobe JSON. Width and height are the
  display size, after pixel aspect ratio and rotation. Alpha comes from
  `pix_fmt` or the VP8/VP9 `alpha_mode` tag. Cover art in audio files is not
  counted as video.

## Preview frames (`FrameServer`)

* Each source has a background thread running one streaming ffmpeg decoder:
  `-ss … -i … -vf fps=R:start_time=0:round=up,scale=… -f rawvideo -pix_fmt bgra -`.
* A request up to 2 s ahead of the stream is reached by reading forward.
  Anything else restarts the decoder at the new point.
* The `fps=…:round=up` filter makes frame N the last source frame at or before
  N's time. Seeking and sequential playback return byte-identical frames even
  when the source rate differs from the project rate.
* Each source has one "wanted" slot, so repeated 60 Hz requests are free and
  scrubbing drops stale work.
* Frames live in a 512 MB LRU cache. During playback (`set_playing(true)`) the
  decoder reads 0.5 s ahead. Idle decoders exit after 10 s, and dropping the
  server kills its ffmpeg processes.
* `cached_video_frame` returns a frame only if that exact frame is cached.

Measured on Apple Silicon at 720p: first frame about 270 ms, next frame
about 2 ms, seek about 150 ms. 30 fps playback dropped no frames.

## Thumbnails and waveforms (`Thumbnailer`)

* Three worker threads take the newest request first, with a bounded queue.
  Failures are remembered so they aren't retried.
* `thumbnail(path, s)` snaps to 0.5 s and is used for the filmstrip.
  `thumbnail_exact(path, s)` uses millisecond keys and is used at frame-level
  zoom, where every frame cell must show its own picture.
* `waveform(path, seconds_per_bucket)` decodes audio once to 8 kHz mono f32,
  then caches peaks per bucket size. Sources without audio return `None`.

## Proxies (`proxy.rs`)

* `proxy_path(original, w, h)` is `<dir>/Proxies/<stem>_<w>x<h>.mov`.
* `generate_proxy(src, dst, w, h, has_alpha, duration_s, cancel, progress)`
  encodes ProRes 422 Proxy, or ProRes 4444 for sources with alpha. Every
  frame is a keyframe, so seeking is cheap.
  * Timing: frames pass through 1:1 (`-fps_mode passthrough`), so proxy
    frame N is source frame N. A test checks this.
  * Video only: audio always plays from the original.
  * The file is written as `<name>.partial.mov` and renamed when complete,
    so a cancelled or failed encode never leaves a file that could be picked
    up for playback.
  * Progress comes from `ffmpeg -progress`; setting the `cancel` flag kills
    ffmpeg.

## Audio (`AudioEngine`)

* The cpal output stream lives on its own thread, because the stream can't
  move between threads on macOS.
* Sources are decoded in the background to f32 at the device's rate and
  channel count, then cached for the engine's lifetime (about 23 MB per minute
  of stereo 48 kHz).
* `play(segments, from_s)` replaces the mix. Segment positions are converted
  to whole samples once, so mixing is sample-exact. A source still decoding
  joins in sync once it's ready.
* The audio callback only *tries* the lock. If it can't get it, it plays one
  buffer of silence and the clock doesn't advance, so sound and clock stay
  aligned.
* `position_s()` counts played samples, smoothed and monotonic. While playing,
  the UI uses it as the master clock.
* `AudioEngine::new` fails if there is no output device or it isn't f32. The
  app then plays silently, timed by the wall clock.
