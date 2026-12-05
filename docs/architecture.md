# Architecture

A minimal desktop video editor in Rust with a GPUI interface. The guiding rule
is that **the timeline document has one owner and one editing path**. The UI,
the control socket and the `vectl` CLI all apply the same serializable
`timeline::Command` values through `timeline::Editor::apply`. Whatever an
agent can do over the socket behaves exactly like the same action in the UI.

## Crates

```
crates/
  timeline/   pure model + editing API + undo + settings + JSON protocol (no UI, no I/O)
  media/      ffprobe/ffmpeg + image crate + cpal: probing, frames, thumbnails, audio
  app/        GPUI binary `video-editor`: preview, timeline UI, settings, control socket
  vectl/      CLI: talks to the running app's socket, or edits .vproj files offline
samples/      generated test media (see testing.md)
docs/         this documentation
```

Dependencies only point one way:

```
app ──► media ──► timeline
vectl ─► media ──► timeline        timeline depends only on serde / thiserror
```

| Crate | Owns | Read next |
|---|---|---|
| `timeline` | Document model, frame math, every edit, undo/redo, project settings, protocol types | [timeline-model.md](timeline-model.md), [control-protocol.md](control-protocol.md) |
| `media` | Probing, preview frames, thumbnails, waveforms, audio playback | [media.md](media.md) |
| `app` | Window, preview compositing, timeline view, interactions, control socket server | [ui.md](ui.md) |
| `vectl` | Command-line client (live and offline) | [../crates/vectl/README.md](../crates/vectl/README.md) |

## Key decisions

1. **Integer frames everywhere.** Positions and durations are `i64` frames
   at a rational project `FrameRate`, so a sub-frame position can't be
   represented. Seconds appear only at the edges (probing, audio, display).
2. **Validate, then mutate.** Every `Timeline` operation checks all its
   preconditions before it changes anything, so a failed edit is a no-op.
   `Timeline::validate` checks the invariants and is asserted after every
   `Editor::apply` in debug builds.
3. **Snapshot undo.** `Editor` keeps up to 200 whole-`Timeline` clones.
   Documents are small, so this is simpler and more reliable than inverse
   commands.
4. **Linked A/V is one clip.** A video with audio is a single `Video` clip with
   `linked_audio = true`, so it can never drift out of sync.
   *Separate Audio* splits it into two independent clips.
5. **ffmpeg as a subprocess.** `ffmpeg`/`ffprobe` are spawned as child
   processes, not linked as libraries. That avoids native build pain and
   handles every format ffmpeg supports. Stills are decoded in-process with
   the `image` crate so alpha is exact.
6. **Non-blocking media.** The UI thread never decodes or probes. Media
   services return what is cached, schedule the rest on background threads,
   and call an `on_ready` callback that triggers a redraw.
7. **GPUI layer compositing.** The preview stacks one image per visible track
   (bottom track first). GPUI blends the layers, so PNG transparency works
   with no CPU compositing.
8. **Control socket on the UI thread.** Socket requests are parsed on a
   background thread but executed on the GPUI foreground against the live
   `AppState`, so the UI updates immediately and never races the API.

## Data flow

```
mouse / keys ─┐
socket JSON ──┼─► AppState::apply(Command) ─► Editor::apply ─► Timeline (validated)
vectl (live) ─┘                                     │
                                                    ▼
                                    after_document_change (selection, playhead,
                                    playback restart) ─► cx.notify() ─► re-render
```

`vectl --project file.vproj` runs the same `Editor::apply` in-process on a
project file instead of the live app.

## Building

GPUI precompiles its Metal shaders at build time, which needs the Metal
Toolchain (`xcodebuild -downloadComponent MetalToolchain`). Without it, enable
GPUI's `runtime_shaders` feature in `crates/app/Cargo.toml`.

```sh
cargo run -p video-editor --release -- [media files... | project.vproj]
cargo test --workspace
```
