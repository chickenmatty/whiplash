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
| `export.rs` | `export`, `export_plan`: render the timeline to a video file in windows |
| `hdr.rs` | `probe_color`, `Hdr`: HLG/PQ and BT.601/full-range detection, tone-map filter |
| `still.rs` | Still-image loading and fitting |
| `cache.rs` | Byte-bounded LRU cache |
| `ffmpeg.rs` | Process spawning, binary lookup, child cleanup |

## Contracts

* **HDR:** an HLG or PQ video is tone mapped to SDR BT.709 by the decoder
  (`Hdr::tonemap_filter`, after scaling to the preview size), so the preview
  and thumbnails look like the export.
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
* `prefetch(path, frame)` is a low-priority warm-up: it probes the source,
  starts its decoder and caches `frame` without replacing the wanted slot or
  moving the playback position. A source that is playing only prefetches
  frames its stream reaches by reading forward. While playing, the preview
  prefetches the first frame of each track's next clip 1.5 s before the cut.
  If a frame is still missing at the cut, the track keeps its previous frame
  for up to 1 s instead of going blank.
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

## Export (`export.rs`)

`media::export(&Timeline, dst, &cancel, progress)` renders the whole document.
It blocks, so callers use a thread (the app's job and `vectl` do).
`export_plan` / `export_window_plan` build the ffmpeg inputs and
`filter_complex` graphs without running anything, and are what the unit tests
inspect.

**Windows.** ffmpeg opens all inputs of a graph at once, and each decoder
brings threads, so one graph for hundreds of clips fails with "Resource
temporarily unavailable". The export renders the timeline in *windows* that
open at most 16 picture clips (32 sound clips for audio) each:

1. **Audio pass**, if any clip has sound: one ffmpeg per window mixes it to
   48 kHz stereo `f32le`, appended to a temp file. Window edges and clip
   pieces are rounded cumulatively (`sample(frame)`), so they tile with no
   gap or overlap. A window without sound writes exact silence.
2. **Video pass**: one ffmpeg per window renders raw `yuv420p` frames to a
   pipe. A single *encoder* ffmpeg reads them back to back from stdin, plus
   the audio file, and writes the container. The next window's renderer is
   started while the current one streams. Nothing is encoded twice. Progress
   is the number of frames written to the encoder (the audio pass is the
   first 5 %).
3. `windows(tl, pass, max)` picks edges at clip edges, preferring points that
   cut no video clip in two (a cut clip is reopened at the right source frame:
   exact, but a second seek), then the latest. Stills and sound are cheap to
   cut. More than `max` clips overlapping at one instant exceeds the limit
   rather than failing.

Windowed output is frame-for-frame identical to a single window (tested by
frame hashes).

**One window renders:**

* **Canvas.** `color=black` at the project size and rate, trimmed to the
  window. Output length is exact: the frame count equals `Timeline::duration()`.
* **Pictures.** Tracks are composited bottom first, like the preview. Hidden
  tracks are skipped. Each clip is its own input (`-ss source_in -t duration`
  on the **original** file, never a proxy), then
  `fps=R:start_time=0:round=up` (the preview decoder's filter, so the same
  source frames are chosen), `tpad` + `trim=end_frame` (`duration + 1`
  frames even if the source runs short: `overlay` can drop the last frame of
  a stream that ends exactly at it, which showed as a black frame at clip
  ends; the extra frame is never shown), `setpts` to its position,
  `scale=W:H:force_original_aspect_ratio=decrease` (fitted and upscaled like
  the preview's "contain") and `overlay` centred, enabled only between the
  clip's first frame and its end. Alpha is kept (`yuva420p`).
* **Stills** are decoded by `still::load_still` (EXIF orientation, exact
  alpha), written to a temp PNG and looped at the project rate. RGB is
  converted to YUV with the BT.709 matrix.
* **Colour.** Raw frames between the two ffmpegs carry no tags, so every clip
  must already be BT.709 limited range when it leaves its window; the encoder
  input is tagged that way with `setparams`. `hdr::probe_color` (ffprobe,
  cached per file version) says what each source is:
  * **HLG / PQ** (`color_transfer` `arib-std-b67` / `smpte2084`) are tone
    mapped to SDR BT.709 *after* scaling: `zscale` to linear (nominal peak
    100 nits), BT.2020 → BT.709 primaries, `tonemap` (`mobius` for HLG,
    `hable` for PQ), `zscale` back to BT.709. The same filter is applied by
    the preview decoder and thumbnails, and a test checks that preview and
    export agree.
  * **Full range or BT.601/470BG** YUV (camcorder `yuvj420p`, untagged SD of
    576 lines or fewer) is converted with `zscale` to BT.709 limited range.
* **Colour correction.** A clip whose `Timeline::grade_runs` has any
  correction is converted to RGB (`scale=in_color_matrix=bt709:in_range=tv`,
  `gbrp`, or `gbrap` with alpha), graded by one `lut3d` per run of frames
  with the same corrections (`enable=between(t,…)` when the run doesn't
  cover the whole piece, so an adjustment layer's edges are frame exact),
  and converted back to BT.709 limited range. The LUTs are 33³ `.cube`
  files sampled from `timeline::color::eval_chain` and written to the temp
  folder before rendering (`color::write_lut`), named by the chain's key.
  Ungraded clips are not converted at all.
* **Sound.** Every clip with audio on a track that is not muted
  (`linked_audio` video clips and audio clips; an image has none): 48 kHz
  stereo float, `apad` + `atrim=end_sample` to its exact length, `adelay=NS`
  to its sample-exact start, then `amix=normalize=0` (a plain sum, like the
  preview mixer). With no sound the file has no audio stream.
* **Output.** `Encoding::ffmpeg_args()` for the codec, constant frame rate
  (`-fps_mode cfr -r R`, NTSC rates stay exact), BT.709 colour tags, `-f mp4`
  (`mov` for ProRes) whatever the destination's extension. The picture path is
  8 bit 4:2:0 end to end, whatever the source bit depth.
* **Files.** The encoder writes `.<name>.partial` next to the destination and
  it is renamed over `dst` only after success. Cancel (the `cancel` flag,
  polled every 25 ms) kills every ffmpeg and removes the partial file, so an
  existing file at `dst` is never damaged by a failed or cancelled export. Any
  failure also kills the renderer that was started early.
* **Shutdown.** Running exports are registered, and
  `media::kill_running_exports()` (called when the app quits) kills their
  ffmpeg processes and deletes the partial and temp files.
* **Cost.** Time is dominated by decoding and by the encoder: about 1.2x real
  time for 232 clips of 4K H.264 on an 8-core Apple Silicon Mac. Temp disk use
  is the audio, 8 bytes per sample frame (about 23 MB per minute).

## Colour correction (`color.rs`)

`color::grade_frame(frame, chain)` applies corrections to a BGRA preview
frame (alpha untouched): the tone stage comes from 256-entry tables
(`timeline::color::Grade`), then the hue/saturation matrix, colour ranges and lightness,
quantised to 8 bit between corrections. A single tone-only correction is a
plain per-channel lookup. Colour ranges are per pixel HSL maths, so they live in the 33³ LUT in the export like everything else (a narrow custom range is smoothed by the LUT spacing of about 8 levels). Frames over 64 K pixels are split across up to 8
threads (a 720p frame takes about a millisecond in release builds). The
export samples the same functions into a 3D LUT, and a test checks that an
exported pixel matches `grade_frame` within the 4:2:0 / limited-range error.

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
