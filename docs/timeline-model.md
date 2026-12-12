# Timeline model and editing API

Everything here lives in `crates/timeline` and has no UI or I/O dependencies.

## Time

* `FrameRate { num, den }` is rational: 29.97 fps is `30000/1001`.
  `FrameRate::from_f64` recognises the NTSC rates.
* `Frame = i64`: every position and duration on the timeline, at the
  project rate.
* Conversions:

| Function | Rounding | Used for |
|---|---|---|
| `seconds_to_frame_round(s)` | nearest | mouse → frame, snapping, re-timing |
| `seconds_to_frame_floor(s)` | down | "which frame is showing at time t" (playback) |
| `whole_frames_in(s)` | down, ≥ 0 | media length (a partial trailing frame is unusable) |
| `frame_to_seconds(f)` | exact | audio, media decoding |
| `timecode(f)` | — | `HH:MM:SS:FF` display (non-drop-frame) |

## Document

```
Timeline { frame_rate, width, height, encoding, use_proxies, media: [Media], tracks: [Track] }
Media    { id, name, info: MediaInfo { path, kind, duration_seconds, has_video,
                                       has_audio, width, height, source_fps, has_alpha },
           proxy?: Proxy { path, width, height }, color?: ColorCorrection }
Track    { id, name, muted, hidden, clips: [Clip] }          // index 0 = top layer
Clip     { id, media, kind: video|audio|image|adjustment, name,
           start, duration, source_in, linked_audio,         // all frames
           color?: ColorCorrection }
Gap      { track, start, end }                               // derived, never stored
```

* **Tracks are generic.** Any clip kind can go on any track. Track 0 is the
  top row in the UI and the top-most layer in the preview.
* **`source_in`** is the offset into the source, in project frames. The source
  time shown at timeline frame `t` is
  `frame_to_seconds(source_in + (t - start))`. Images always have
  `source_in = 0` and no length limit.
* **Ids** (`MediaId`, `TrackId`, `ClipId`) come from one counter and are
  never reused. Loading a project repairs a missing or stale counter.

### Invariants

`Timeline::validate` enforces these, and every operation keeps them:

* clips on a track are sorted by `start` and never overlap (touching is fine);
* `start >= 0`, `duration >= 1`, `source_in >= 0`;
* video and audio clips stay within their source: `source_in + duration <= media frames`;
* ids are unique; the frame rate is non-zero;
* colour corrections are in range (see [Colour correction](#colour-correction));
* adjustment-layer clips, and only they, use the `adjustment` media item.

Operations validate before mutating, so **a failed operation changes nothing**.

## Operations

| Method / `Command` op | Behaviour |
|---|---|
| `add_media` / `add_media` | Registers probed media. No clip is created. |
| `add_track(name?, index?)` / `add_track` | Inserts a track (default: at the bottom). |
| `remove_track`, `move_track`, `set_track_muted`, `set_track_hidden` | Track management. Removing a track also removes its clips. |
| `add_clip_from(track, media, start, source_in, duration?)` / `add_clip` | `duration` defaults to the rest of the source, or 5 s for images. Errors on overlap, a negative start, or going past the source end. A video with audio becomes a **linked** clip. |
| `append_clip(track, media)` | Places the clip at the end of the track. |
| `move_clip(clip, track, start)` / `move_clip` | Moves within a track or to another track. Errors on overlap. |
| `trim_start(clip, start)` / `trim_start` | Moves the left edge; the right edge stays fixed and `source_in` moves with the edge. Can't go before the source start. |
| `trim_end(clip, end)` / `trim_end` | Moves the right edge (`end` is exclusive). Can't go past the source end. |
| `set_duration` / `set_duration` | Same as `trim_end(start + duration)`. |
| `split_clip(clip, at)` / `split_clip` | `at` must be strictly inside the clip. The left half keeps the id, the right half gets `source_in + offset` and keeps the linked flag. |
| `delete_clip` / `delete_clip` | Removes the clip and leaves a gap. |
| `duplicate_clip(clip, track, start)` / `duplicate_clip` | Places a copy (same media, kind, source window, linked flag; new id) at `start`. Errors on overlap, including with the original. |
| `clear_range(track, start, end)` | Empties `[start, end)` on a track: clips inside are removed, clips crossing an edge are trimmed to it (`source_in` follows a moved left edge), and a clip spanning the range is split around it (the right part gets a new id). |
| `paste_clips(track, start, clips)` / `paste_clips` | Recreates `ClipTemplate`s (a clip without id and position, plus `offset` frames and `track_offset` tracks from the paste point) and **overwrites** what they cover via `clear_range`. Tracks missing below `track` are added at the bottom. Errors on unknown media, a template its media can't back (e.g. audio from a silent video), going past the source end, or templates overlapping each other. `ClipTemplate::from_clips` builds templates relative to the earliest clip and top-most track. |
| `separate_audio(clip)` / `separate_audio` | See [Linked audio](#linked-audio). |
| `delete_gap(track, frame)` / `delete_gap` | See [Gaps](#gaps). |
| `delete_all_gaps_in_track` / `delete_all_gaps` | See [Gaps](#gaps). |
| `apply_settings(change)` / `set_project_settings` | See [Project settings](#project-settings). |
| `set_use_proxies(enabled)` / `set_use_proxies` | See [Proxies](#proxies). |
| `set_clip_color(clip, color?)` / `set_clip_color` | See [Colour correction](#colour-correction). |
| `set_media_color(media, color?)` / `set_media_color` | See [Colour correction](#colour-correction). |
| `add_adjustment_layer(track?, index?, start, duration?, color?)` / `add_adjustment_layer` | See [Colour correction](#colour-correction). |
| — / `batch { commands }` | Atomic: everything applies or nothing does. One undo step. |

Queries: `duration`, `clip`, `locate`, `clip_track`, `clips_at(frame)`,
`gaps(track)`, `all_gaps`, `gap_at`, `is_range_free`, `media_frames`,
`snap_points(exclude)`, `grades_at(track_index, clip, frame)`,
`grade_runs(track_index, clip, lo, hi)`, `adjustment_media`, `validate`.

### Linked audio

Importing a video that has an audio stream creates **one** `Video` clip with
`linked_audio = true`, so audio and video share `start`, `duration` and
`source_in` and can't drift apart.

`separate_audio` clears the flag and creates an `Audio` clip with identical
timing. That clip goes on the track directly below if that range is free;
otherwise a new track ("Audio N") is inserted directly below. From then on the
two clips are independent. Separating a clip that isn't linked returns
`NotLinked`.

### Gaps

A gap is empty space **before** a clip on a track: either between two clips,
or between frame 0 and the first clip. The space after the last clip is not
a gap.

* `delete_gap(track, frame)` closes the gap containing `frame`. Every later
  clip on **that track only** shifts left by the gap's length.
* `delete_all_gaps_in_track(track)` packs the track from frame 0.
* `delete_all_gaps()` packs every track.

Order and durations are always preserved. A linked A/V clip stays in sync
because it is one clip. Separated audio sits on another track and is
deliberately independent.

## Colour correction

A `ColorCorrection` (`timeline::color`) works on gamma-encoded RGB in 0..1,
in this order:

1. **Tone**, per channel: `exposure` in stops (applied in linear light),
   `contrast` around mid grey (±1 = slope ×4 / ×¼), `highlights` and
   `shadows` (bumps peaking at 2/3 and 1/3 that leave black and white
   alone), then the `master` curve and the channel's own curve. Curves are
   monotone cubic splines through 2–16 points, flat outside the first and
   last point; an empty curve is the identity.
2. **Colour**: `hue` rotation (degrees) and `saturation` (-1 = greyscale,
   +1 = double) as one 3×3 matrix around the grey axis (Rec. 709 weights).
3. **Colour ranges** (`colors`): hue / saturation / lightness for the pixels
   of one hue range only. A range's target is one of six presets (`reds`
   0°, `yellows` 60°, `greens` 120°, `cyans` 180°, `blues` 240°, `magentas`
   300°, each 120° wide, so neighbouring presets overlap and their weights
   add up to 1 around the wheel), or a custom range `{hue, width}` (centre
   0..360°, width 10..180°). A pixel's weight is a raised cosine of its
   hue's distance from the centre, times a ramp on its chroma, so greys,
   black and white are never touched. Weighted, the range's `hue` rotates
   the HSL hue, `saturation` scales saturation (-1 = grey) and `lightness`
   mixes towards white or black. Ranges apply in order, each to the result
   of the previous. At most 16; a preset appears at most once. Zero preset
   ranges are dropped when a grade is stored (`ColorCorrection::tidy`), but
   a zero custom range is kept, so a target picked in the UI isn't lost.
4. **Lightness**: mixes towards white (+) or black (−).

Every field defaults to "no change", so `ColorCorrection::default()` is the
identity, and identity corrections are stored as `None`. Out-of-range or
non-finite values and malformed curves are rejected (`Invalid`).

A correction can live in three places:

| Where | Command | Applies to |
|---|---|---|
| `Clip.color` on a video or image clip | `set_clip_color` | that clip |
| `Media.color` on a video or image source | `set_media_color` | every clip of that media, before the clip's own |
| `Clip.color` on an **adjustment layer** | `set_clip_color` | every picture on visible tracks below it, while it covers them |

An adjustment layer is a `ClipKind::Adjustment` clip. It shows nothing
itself, has no sound, can be any length and is trimmed, split, moved, copied
and pasted like an image clip. Its media is the project's single
`MediaKind::Adjustment` item (no path), created by the first
`add_adjustment_layer`. That command puts the clip on `track` if given (an
overlap fails), otherwise on a new track ("Adjustment N") inserted at `index`
(default 0, the top); track, media and clip are one undo step. A hidden
track's adjustment layers do nothing.

`grades_at(track_index, clip, frame)` lists the corrections a picture gets,
innermost first: the media's, the clip's, then each covering adjustment
layer from the nearest track above to the top. Preview and export both use
it, so they agree. An adjustment layer grades each layer below it
separately; where the top picture is opaque that is the same as grading the
composite, and empty canvas stays black. Split, duplicate and paste keep a
clip's correction.

## Project settings

`SettingsChange { width?, height?, frame_rate?, encoding? }` is applied
atomically through `Command::SetProjectSettings` (fields are flattened in
JSON).

* Width and height must be even and between 16 and 8192 px. The frame rate
  must be between 1 and 240 fps.
* **Changing the frame rate re-times every clip.** `start`, `end` and
  `source_in` are converted through seconds and rounded to the nearest new
  frame. Each track is then fixed up so clips keep their order, never
  overlap, last at least one frame and stay inside their source. The app
  converts the playhead the same way, including on undo and load.
* `Encoding { video_codec: h264|h265|pro_res, quality: high|medium|low, audio_bitrate_kbps }`
  defaults to H.264, CRF 18, AAC 192 kb/s in MP4. `Encoding::ffmpeg_args()`
  builds the codec arguments for the export (see [media.md](media.md#export)).
  Project files without the field load with the default.

## Proxies

`Media::proxy` records a smaller copy of a video source, used only for
picture decoding (preview, thumbnails). It is attached with
`Command::SetMediaProxy { media, proxy }` (`proxy: null` detaches it); only
`video` media can have one. The document only *records* the proxy. Whether
it is used is decided at playback time: if the file doesn't exist, the
original is used. So deleting a proxy file never breaks a project.
Project files without the field load as "no proxy".

`Timeline::use_proxies` (default `true`) switches proxy playback off for the
whole project without detaching anything: `Command::SetUseProxies { enabled }`
(one undo step). With it off, pictures decode from the originals and the
proxies stay attached and on disk, ready to be switched back on. It is only
written to project files when `false`, so older files load with proxies on.
Exports never use proxies either way.

`ProxySize` is `{"scale": 0.5}` or `{"height": 540}`. `dimensions(w, h)`
gives even sizes of at least 16 px and never upscales.

## Editor (undo / redo)

`Editor` wraps a `Timeline`:

* `apply(&Command)` is one undo step, recorded only if the document actually
  changed.
* `undo`, `redo`, `can_undo`, `can_redo`. A new edit clears redo, and history
  is capped at 200 steps.
* `revision()` increments on every change; UIs use it as a cheap "changed?" check.
* `replace(timeline)` loads a document and clears history.
* `to_json` / `from_json`: the `.vproj` format is the `Timeline` as pretty JSON.

## Errors

`EditError`: `ClipNotFound`, `TrackNotFound`, `MediaNotFound`,
`Overlap(clip)`, `NegativeStart`, `EmptyClip`, `OutOfSource { available }`,
`BadSplitPoint`, `NotLinked`, `NoGap { track, frame }`, `EmptyMedia`,
`Invalid(msg)`. Their `Display` text is what the socket and the status bar
show.
