# AGENTS.md

Instructions for AI coding agents (and humans) working on this repository.

## What this is

A minimal desktop video editor in Rust with a [GPUI](https://gpui.rs) UI. It
has a frame-accurate multi-track timeline, linked audio/video, transparent
images, gap management, project settings, and a JSON control API. macOS is
the development platform.

```
crates/timeline   model + editing API + undo + settings + protocol types (pure Rust)
crates/media      ffprobe/ffmpeg, image crate, cpal: probing, frames, thumbnails, audio
crates/app        GPUI binary `whiplash`
crates/vectl      CLI client for the control socket / offline .vproj editing
samples/          small generated test media (committed)
docs/             documentation (start at docs/README.md)
```

## Commands

```sh
cargo build --workspace
cargo test --workspace                        # must stay green
cargo test -p timeline                        # fast loop for model changes
cargo run -p whiplash -- samples/av_30fps.mp4 samples/transparent_circle.png
cargo run -p vectl -- state --summary         # inspect the running app
```

Requirements: `ffmpeg`/`ffprobe` on `PATH`, and the Metal Toolchain
(`xcodebuild -downloadComponent MetalToolchain`). Without the toolchain,
enable GPUI's `runtime_shaders` feature in `crates/app/Cargo.toml`.

## Rules

1. **Edit the document only through `Editor::apply(&Command)`.** In the app
   that means `AppState::apply`. Never mutate `Timeline` fields from UI code.
   New editing features need a `Timeline` method, a `Command` variant (and,
   if useful, a `vectl` subcommand). That keeps the UI, the socket and the CLI
   identical.
2. **Positions are integer frames.** Don't store seconds or floats in the
   document. Convert at the edges with the `FrameRate` helpers (`round` for
   snapping, `floor` for "frame at time t"). Don't hard-code frame rates,
   durations or dimensions.
3. **Validate before mutating.** A failing `Timeline` operation must leave the
   document untouched, and `Timeline::validate` must hold after every
   command. Add a test that proves both.
4. **Keep `timeline` pure.** No UI, I/O or media dependencies. Only `media`
   touches files and processes. Only `app` depends on GPUI.
5. **Never block the UI thread** with probing, decoding or file I/O. Use the
   media services, which return immediately and call `on_ready`, or
   `cx.background_executor()`.
6. **Respect the media contracts.** Frames are BGRA8 with straight alpha.
   `FrameServer` positions are in project frames.
7. **Protocol changes are API changes.** Keep the JSON shapes in
   `docs/control-protocol.md` and the tests in `crates/timeline/tests/json.rs`
   in sync. Add fields with `#[serde(default)]` so old project files still load.
8. **Keyboard:** GPUI resolves key bindings before key-down listeners. Editor
   shortcuts are scoped with `!ProjectSettings && !ProxyDialog && !ColorHex`
   (`EDITOR_CONTEXT` in `main.rs`); a new text-entry surface needs its own
   key context, added to that predicate.
9. **Export reads originals, never proxies** (`media::export`), and stills go
   through the `image` crate like the preview. Keep the export graph in
   step with the preview: layer order, "contain" fitting, hidden tracks
   (picture) vs muted tracks (sound). Frames between the export's ffmpeg
   processes are raw and untagged, so every clip must be BT.709 limited range
   before it leaves its window (see `hdr.rs`).
10. **Pictures decode from `ProxyResolver::picture_path`**, never from
   `media.info.path` directly, so proxies are used when present and deleted
   proxies fall back to the original. Audio always uses the original.

## Working with the running app

* Drive and inspect it with `vectl` or raw JSON on the socket (see
  `docs/control-protocol.md`). Read `state` first and use real ids, don't
  guess them.
* When testing, use your own socket (`WHIPLASH_SOCKET=/tmp/<unique>.sock`)
  and stop **only the process you started**, by PID. Never
  `pkill whiplash`: the user may have their own instance open.
* Imports are probed asynchronously. Wait until `state` shows the clips
  before editing them.
* For UI changes, check the real app (screenshot, and synthetic mouse or key
  events if needed), not just the build. See `docs/testing.md`.

## Definition of done

* `cargo build --workspace` has no new warnings, and `cargo test --workspace`
  passes.
* New timeline behaviour has tests in `crates/timeline/tests/`, including
  failure cases that leave the document unchanged.
* UI changes were checked in the running app.
* Relevant docs (`docs/`, `README.md`, `crates/vectl/README.md`) are updated.
* Commit messages are imperative and describe the behaviour change.

## Known gaps

* Export renders from the original media in windows of a few clips: no per-clip
  volume, speed, transitions or effects other than colour correction exist in
  the model yet. The picture path is 8 bit 4:2:0, whatever the source bit
  depth, and colour correction is 8 bit too (a 33³ LUT in the export).
* Adjustment layers grade each layer below them separately, not the
  composite (the same wherever the top picture is opaque).
* Several selected clips can't be moved or trimmed together yet.
* An `import` over the socket can create up to three undo steps (track, media,
  clip).
