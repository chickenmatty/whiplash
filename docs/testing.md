# Testing

```sh
cargo test --workspace          # everything
cargo test -p timeline          # core model (fast, no media needed)
cargo test -p media             # needs ffmpeg/ffprobe and samples/
cargo test -p vectl             # CLI end-to-end (offline + fake socket server)
cargo test -p whiplash          # ruler and recent-projects unit tests
```

## Suites

| Location | Covers |
|---|---|
| `crates/timeline/src/time.rs` | Frame-rate conversions (unit) |
| `crates/timeline/tests/time.rs` | NTSC round trips, rounding at boundaries, media length at many rates |
| `…/tests/clips.rs` | add, move, trim, split, delete, snap points, `clips_at`, tracks |
| `…/tests/separate_audio.rs` | timing, placement (track below or a new track), independence afterwards |
| `…/tests/paste.rs` | duplicate (overlap with the original), `clear_range` remove/trim/split, paste overwrite, multi-track arrangement and added tracks, kind checks, failures unchanged, one undo step each |
| `…/tests/gaps.rs` | detection (including the leading gap), per-track ripple, pack track, pack all |
| `…/tests/editor.rs` | undo/redo, failed commands don't touch history, atomic batches, revision |
| `…/tests/json.rs` | exact JSON shapes of Command/Request/Response; project round trip; invalid docs rejected |
| `…/tests/settings.rs` | size validation, frame-rate re-timing, encoding defaults, old projects load |
| `…/tests/property.rs` | about 25k random commands; invariants hold, failures are no-ops, undo walks back exactly |
| `crates/media/tests/media.rs` | probing, BGRA output, exact frames at mixed rates, PNG alpha, waveforms, audio (skipped without a device) |
| `crates/media/tests/export.rs` | export: graph (layer order, hidden/muted tracks, originals not proxies), exact frame counts, gaps, clip start/end frames, alpha and colour, fitting, audio placement, NTSC, ProRes/H.265, cancel and failure leave no files (about 25 s); `export_kill.rs` checks that quitting kills a running export |
| `crates/media/tests/export_scale.rs` | windows (tiling, limits, avoiding cuts), windowed output equals single-window output frame by frame, a 300-clip export, HLG tone mapping (and preview parity), full-range BT.601 camcorder colours |
| `crates/vectl/tests/cli.rs` | offline editing, frame argument formats, raw/stdin, exit codes, live framing via a fake server |

`crates/timeline/tests/common/mod.rs` has the fixtures (`video_av`,
`video_only`, `audio`, `png_alpha`) and a helper that asserts a failed edit
left the timeline unchanged.

## Sample media

`samples/` is committed and used by the media tests. To regenerate it:

```sh
cd samples
ffmpeg -y -f lavfi -i testsrc2=size=1280x720:rate=30 -f lavfi -i "sine=frequency=440:sample_rate=48000" \
       -t 6 -c:v libx264 -pix_fmt yuv420p -c:a aac -shortest av_30fps.mp4
ffmpeg -y -f lavfi -i "smptebars=size=1280x720:rate=25" -t 4 -c:v libx264 -pix_fmt yuv420p video_only_25fps.mp4
ffmpeg -y -f lavfi -i "sine=frequency=220:sample_rate=44100" -t 5 tone.wav
ffmpeg -y -f lavfi -i "color=c=red@0.0:size=400x400,format=rgba,geq=r='255*lt(hypot(X-200,Y-200),150)':g='80':b='200':a='255*lt(hypot(X-200,Y-200),150)'" \
       -frames:v 1 transparent_circle.png
ffmpeg -y -f lavfi -i "mandelbrot=size=800x600" -frames:v 1 opaque.jpg
```

`testsrc2` burns a timestamp and frame counter into the top-left corner, so a
screenshot shows exactly which frame the preview is displaying.

## Checking the real app

Unit tests don't cover rendering or input. For UI changes, run the app and
drive it:

```sh
export WHIPLASH_SOCKET=/tmp/ve-test.sock            # don't collide with a user's running app
export WHIPLASH_RECENT=/tmp/ve-test-recent.json      # keep test projects out of Recent Projects
./target/debug/whiplash samples/av_30fps.mp4 samples/transparent_circle.png &
APP_PID=$!
target/debug/vectl state --summary                   # imports are async: wait until clips appear
target/debug/vectl seek 60
screencapture -x /tmp/shot.png                       # macOS screenshot to inspect
kill $APP_PID                                        # never `pkill whiplash`
```

* Set up state over the socket, then check the result with `state`. Socket
  edits use the same code path as mouse edits.
* For real mouse and keyboard input, a small CoreGraphics `CGEvent` tool works
  well (click, drag, scroll with modifiers, key codes). Screen coordinates are
  in points.
