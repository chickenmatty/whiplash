# Control protocol

The running app can be inspected and edited programmatically, with no mouse
or UI automation. The types are in `crates/timeline/src/protocol.rs`
(`Request`, `Response`, `SessionState`) and `command.rs` (`Command`,
`Outcome`). The server is `crates/app/src/control.rs`.

## Transport

* Unix domain socket at `$WHIPLASH_SOCKET`, default `/tmp/whiplash.sock`.
  The app removes a stale socket file when it starts.
* Newline-delimited JSON: one `Request` per line, exactly one `Response` line
  back, in order. A connection can carry any number of requests.
* Requests run on the UI thread against the live editor, so the window
  updates immediately. `import` is probed on the connection thread first, so
  slow files don't freeze the UI.

```sh
printf '%s\n' '{"req":"state"}' | nc -U /tmp/whiplash.sock
# or, more conveniently:
vectl state --summary
```

## Requests

| Request | JSON | Notes |
|---|---|---|
| Edit | `{"req":"edit","command":{…}}` | Any [`Command`](#commands); one undo step. |
| Import | `{"req":"import","path":"/abs/clip.mp4","track":2,"start":90,"place":true}` | Probes and registers the file. If `place` (default `true`) or `track` is given, it also adds a clip: `track` defaults to the first track (created if there are none), `start` to the end of that track. Can make up to 3 undo steps. |
| State | `{"req":"state"}` | Full document plus session state. |
| Undo / Redo | `{"req":"undo"}` / `{"req":"redo"}` | Error if there's nothing to undo or redo. |
| Seek | `{"req":"seek","frame":120}` | Clamped to ≥ 0; scrolls to keep the playhead visible. |
| Play / Pause | `{"req":"play"}` / `{"req":"pause"}` | `play` errors on an empty timeline. |
| Select | `{"req":"select","clips":[3,7]}` | `[]` clears the selection; unknown ids are an error. |
| Save / Load | `{"req":"save","path":"/abs/p.vproj"}` | Use absolute paths: the app's working directory isn't yours. |
| Zoom | `{"req":"zoom","pixels_per_second":240}` | Clamped to the valid range; `state` reports the value actually used. |
| Generate proxies | `{"req":"generate_proxies","size":{"scale":0.5},"media":[1,4],"force":false}` | Returns `count`: files that will be encoded. `size` is `{"scale":f}` or `{"height":px}`; `media` defaults to every video. Videos that already have a working proxy (any size) are skipped, and proxy files already on disk at the target size are attached without encoding; `force: true` re-encodes them all. Encoding runs in the background; progress is in `session.proxy_job`. `count: 0` means there was nothing to encode. |
| Cancel proxies | `{"req":"cancel_proxies"}` | Stops the job; finished proxies are kept. Error if no job is running. |
| Export | `{"req":"export","path":"/out/final.mp4","overwrite":false}` | Renders the timeline in the background with the project's encoding settings, from the original media (never proxies). Returns as soon as the job has started; progress is in `session.export_job`, the outcome in `session.last_export`. `path` is used as given, so give it the extension of the codec (`.mp4`, or `.mov` for ProRes). Errors, without starting: an export is already running, the timeline is empty, a source file is missing, the folder doesn't exist, or the file exists and `overwrite` is not `true`. The job works on a snapshot, so editing meanwhile is safe. Nothing is written to `path` unless the export succeeds. |
| Cancel export | `{"req":"cancel_export"}` | Stops the job; `last_export` becomes `{ok:false,error:"cancelled"}`. Error if no export is running. |

## Commands

All frame values are integers at the project frame rate (see
[timeline-model.md](timeline-model.md) for the exact semantics).

```json
{"op":"add_media","info":{…MediaInfo…}}
{"op":"add_track","name":"Overlay","index":0}
{"op":"remove_track","track":8}
{"op":"move_track","track":8,"index":2}
{"op":"set_track_muted","track":8,"muted":true}
{"op":"set_track_hidden","track":8,"hidden":false}
{"op":"add_clip","track":2,"media":1,"start":0,"source_in":30,"duration":90}
{"op":"delete_clip","clip":5}
{"op":"move_clip","clip":5,"track":2,"start":90}
{"op":"trim_start","clip":5,"start":100}
{"op":"trim_end","clip":5,"end":200}
{"op":"set_duration","clip":5,"duration":45}
{"op":"split_clip","clip":5,"at":120}
{"op":"separate_audio","clip":3}
{"op":"duplicate_clip","clip":5,"track":2,"start":300}
{"op":"paste_clips","track":2,"start":300,"clips":[
  {"media":1,"kind":"video","name":"a.mp4","offset":0,"track_offset":0,"duration":90,"source_in":30,"linked_audio":true}]}
{"op":"delete_gap","track":2,"frame":185}
{"op":"delete_all_gaps_in_track","track":2}
{"op":"delete_all_gaps"}
{"op":"set_media_proxy","media":1,"proxy":{"path":"/m/Proxies/a_960x540.mov","width":960,"height":540}}
{"op":"set_use_proxies","enabled":false}
{"op":"set_clip_color","clip":5,"color":{"exposure":0.5,"contrast":0.2,"saturation":-0.3,
 "curves":{"master":[{"x":0,"y":0.05},{"x":0.5,"y":0.55},{"x":1,"y":1}]}}}
{"op":"set_clip_color","clip":5,"color":null}
{"op":"set_media_color","media":1,"color":{"hue":-10,"lightness":0.05}}
{"op":"add_adjustment_layer","start":90,"duration":60,"index":0,"color":{"saturation":-1}}
{"op":"set_project_settings","width":1280,"height":720,"frame_rate":{"num":25,"den":1},
 "encoding":{"video_codec":"h264","quality":"high","audio_bitrate_kbps":192}}
{"op":"batch","commands":[{…},{…}]}
```

In `add_clip`, `source_in` and `duration` are optional. In `paste_clips`,
each clip's `offset`, `track_offset`, `source_in` and `linked_audio` default
to 0/false; pasting overwrites what the clips cover (see
[timeline-model.md](timeline-model.md)) and returns `clips`. In
`set_project_settings`, every field is optional.

Colour corrections (`color`) have the optional fields `exposure` (stops,
-4..4), `contrast`, `highlights`, `shadows`, `saturation`, `lightness`
(each -1..1), `hue` (degrees, -180..180) and `curves` (`master`, `red`,
`green`, `blue`: 2–16 points `{x, y}` in 0..1 with increasing `x`) and
`colors`, up to 16 colour ranges `{target, hue?, saturation?, lightness?}`.
A range's `target` is a preset name (`"reds"`, `"yellows"`, `"greens"`,
`"cyans"`, `"blues"`, `"magentas"`, each at most once) or a custom range
`{"hue": 0..360, "width": 10..180}`; its `hue` is -180..180, `saturation`
and `lightness` -1..1:

```json
{"op":"set_clip_color","clip":5,"color":{"colors":[
  {"target":"blues","saturation":-0.5},
  {"target":{"hue":25,"width":40},"hue":10,"lightness":0.1}]}}
```

A missing field means "no change"; `null` or `{}` removes the correction. A
clip's `color` works on video, image and adjustment-layer clips;
`set_media_color` grades every clip of a video or image source (before each
clip's own). `add_adjustment_layer` returns `clip`: on `track` if given,
otherwise on a new track at `index` (default 0, the top); `duration` defaults
to 5 s. See [timeline-model.md](timeline-model.md#colour-correction).

## Responses

```json
{"status":"ok"}
{"status":"ok","outcome":{"result":"clip","clip":10}}
{"status":"state","timeline":{…Timeline…},"session":{…SessionState…}}
{"status":"error","message":"clip would overlap clip 5 on the target track"}
```

`outcome.result` is one of:

| Result | Fields |
|---|---|
| `none` | — |
| `media` | `media` |
| `track` | `track` |
| `clip` | `clip` |
| `split` | `left`, `right` |
| `clips` | `clips` (ids, from `paste_clips`) |
| `gap` | `gap` |
| `count` | `count` |
| `batch` | `outcomes` |

`SessionState` holds live state that isn't part of the document: `playhead`,
`playing`, `selected_clips`, `selected_track`, `selected_gap` (`{track, start, end}`, only present when a gap is selected), `pixels_per_second`,
`revision`, `can_undo`, `can_redo`, and `proxy_job` while proxies are being generated: `{done, total, created, skipped, current, progress}`. `total` counts the files to encode, `created` those finished so far, `skipped` the videos that already had a proxy. `export_job` is present while an export runs: `{path, progress}` (0..1). `last_export` is present after one has ended, until the next starts: `{path, ok, error?}`, with `error` being `"cancelled"` or the ffmpeg message.

## Typical agent workflow

```sh
V=target/debug/vectl
$V state --summary                    # look before editing: ids, frames, gaps
$V import /abs/path/clip.mp4          # → outcome with the new clip id
$V separate-audio 3
$V move 10 --track 9 --start 2.5s     # frame args accept 90, 2.5s, 00:00:02:15
$V state --compact | jq '.timeline.tracks[0].clips'
```

* Read `state` first and use the ids it returns. Never guess ids.
* Errors are reported, never applied halfway, so it's safe to just try an edit.
* Use `batch` when several edits must succeed or fail together.
* Offline: `vectl --project file.vproj …` applies the same commands to a
  file, without the app.
