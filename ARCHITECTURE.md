# Architecture

A minimal desktop video editor in Rust with a GPUI interface. The guiding rule
is that **the timeline document has one owner and one editing path**. The UI,
the control socket and the `vectl` CLI all apply the same serializable
`timeline::Command` values through `timeline::Editor::apply`.

```
crates/
  timeline/   pure model + editing API + undo + JSON protocol (no UI, no I/O)
  media/      ffprobe/ffmpeg + image crate + cpal: probing, frames, thumbnails, audio
  app/        GPUI binary `video-editor`: preview, timeline UI, control socket
  vectl/      CLI: talks to the running app's socket, or edits .vproj files offline
samples/      generated test media (see bottom)
```

Dependency direction: `app → media → timeline`, `vectl → media → timeline`.
`timeline` depends only on serde/thiserror.

## Time model (frame accuracy)

* `timeline::FrameRate { num, den }` is rational (29.97 = 30000/1001).
* Every timeline position and duration is a `Frame` (`i64`) at the project
  rate. Sub-frame positions cannot be represented, so frame accuracy holds by
  construction.
* Seconds appear only at the edges:
  * media length: `FrameRate::whole_frames_in(duration_seconds)`, a partial
    trailing frame is unusable;
  * mouse position → frame: `seconds_to_frame_round` (snap to nearest frame);
  * "which frame is visible at time t": `seconds_to_frame_floor`.
* `Clip::source_in` is also in project frames. Source time =
  `frame_rate.frame_to_seconds(source_in + (t - start))`. Sources with a
  different native rate are sampled at project-rate instants.

## Document model (`timeline::model`)

* `Timeline { frame_rate, width, height, media: Vec<Media>, tracks: Vec<Track> }`
* `Track { id, name, muted, hidden, clips }`. Tracks are generic and can hold
  any clip kind. **Index 0 is the top track** in the UI and the top-most
  compositing layer.
* `Clip { id, media, kind: Video|Audio|Image, start, duration, source_in, linked_audio }`.
* **Linked A/V:** importing a video that has audio creates *one* `Video` clip
  with `linked_audio = true`. Sync is perfect because it is a single clip.
  `separate_audio` clears the flag and creates an `Audio` clip with identical
  `start/duration/source_in`. It goes on the track below if that range is free,
  otherwise on a new track inserted below. After that the two are independent.
* **Gaps:** empty space before a clip on a track, either between two clips or
  between frame 0 and the first clip. Trailing space is not a gap.
  `delete_gap` shifts the later clips *on that track only* left by the gap
  length. `delete_all_gaps_in_track` packs a track from frame 0.
  `delete_all_gaps` does that for every track. Order and durations are
  preserved. A linked A/V clip stays in sync because it is one clip.
  Separated clips on different tracks are independent by definition.
* Invariants (checked by `Timeline::validate`): clips sorted and
  non-overlapping per track; `start >= 0`; `duration >= 1`; video/audio
  clips stay inside their source. Every operation validates before it
  mutates, so a failed edit is a no-op.

## Project settings (`timeline::settings`)

`Timeline` holds `width`, `height`, `frame_rate` and `encoding`. All of them
change through `Command::SetProjectSettings { width?, height?, frame_rate?, encoding? }`,
so a change is one undo step and is validated atomically. Width and height
must be even and between 16 and 8192 px. The frame rate must be between 1 and
240 fps.

* **Changing the frame rate re-times the document.** Clip edges and source
  in-points are converted through seconds and rounded to the nearest new
  frame. Each track is then fixed up so clips keep their order, never
  overlap, last at least one frame and stay inside their source. The app
  converts the playhead the same way, including on undo and load.
* **Encoding** (`Encoding`) defaults to H.264, high quality (CRF 18), AAC
  192 kb/s in MP4. H.265 and ProRes 422 HQ are the alternatives.
  `Encoding::ffmpeg_args()` gives the ffmpeg codec arguments for the future
  export. Older project files without the field load with the default.

## Editing API

`timeline::Timeline` methods: `add_media`, `add_track`, `remove_track`,
`move_track`, `add_clip(_from)`, `append_clip`, `delete_clip`, `move_clip`,
`trim_start`, `trim_end`, `set_duration`, `split_clip`, `separate_audio`,
`gaps`, `all_gaps`, `gap_at`, `delete_gap`, `delete_all_gaps_in_track`,
`delete_all_gaps`, `snap_points`, `clips_at`, `validate`.

`timeline::Command` is a serde enum (`{"op":"move_clip","clip":5,"track":2,"start":90}`)
mirroring those methods, plus `Batch` (atomic, one undo step).
`timeline::Editor` wraps a `Timeline` with undo/redo and a `revision` counter.
**The UI must mutate the document only via `Editor::apply`**, never by
editing fields directly. This keeps UI and API behaviour identical.

## Control protocol (`timeline::protocol`)

The GUI listens on a Unix socket at `$VIDEO_EDITOR_SOCKET`, defaulting to
`/tmp/video-editor.sock`. It speaks newline-delimited JSON: one `Request` per
line, one `Response` line back. Requests: `edit{command}`,
`import{path,track?,start?,place}`, `state`, `undo`, `redo`, `seek{frame}`,
`play`, `pause`, `select{clips}`, `save{path}`, `load{path}`,
`zoom{pixels_per_second}`. Requests are executed on the GPUI main thread
against the same `Editor` the UI uses, so changes show up immediately.

`vectl` sends these requests, or with `--project file.vproj` applies them
offline to a project file. A `.vproj` file is the `Timeline` serialized as JSON.

## Media (`media` crate)

* `probe(path) -> MediaInfo` uses ffprobe for audio/video and the `image`
  crate for stills (`has_alpha` comes from the decoded color type).
* `FrameServer` serves preview frames, non-blocking, through an LRU cache. A
  streaming ffmpeg decoder (`rawvideo bgra`) handles sequential playback.
  Seeks restart it.
* `Thumbnailer`: filmstrip thumbnails (quantized to 0.5 s), `thumbnail_exact`
  for frame-level zoom (one real frame per cell), and audio waveform peaks.
* `AudioEngine` (cpal) decodes sources to f32 PCM through ffmpeg, mixes the
  active `AudioSegment`s and exposes `position_s()` as the playback master
  clock.
* **Pixel contract:** frames are BGRA8 with straight alpha, which is what
  `gpui::RenderImage` expects. The preview composites by stacking layers in
  GPUI (bottom track first), so PNG transparency shows over lower tracks.

## UI (`app` crate)

* Preview on top. Below it the timeline: ruler, track headers, clip lanes,
  and a playhead.
* Zoom: `Alt + wheel`, anchored at the cursor. Ruler ticks adapt (minutes →
  seconds → frames). At high zoom individual frame cells and thumbnails are
  shown.
* Snapping: all drags quantize to whole frames, then snap magnetically to
  clip edges and the playhead within ~8px. An indicator line shows the active
  snap target.
* Gaps: left-click closes the gap (`delete_gap`). Right-click opens a menu
  with *Delete All Gaps* and *Delete All Gaps in This Track*.
* Clip right-click: *Separate Audio* (linked clips only), *Split at
  Playhead*, *Delete*.

## Building

GPUI shaders are precompiled at build time, which needs the Metal Toolchain
(`xcodebuild -downloadComponent MetalToolchain`). Without it, enable GPUI's
`runtime_shaders` feature in `crates/app/Cargo.toml` instead.
`cargo run -p video-editor` starts the app. `cargo test --workspace` runs the
tests.

Sample media for manual testing is generated into `samples/` with ffmpeg:
`av_30fps.mp4` (video + 440 Hz audio, 6 s), `video_only_25fps.mp4`,
`tone.wav`, `transparent_circle.png` (RGBA) and `opaque.jpg`.
