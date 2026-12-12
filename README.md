# Whiplash

![Whiplash](assets/whiplash-16x9.png)

Whiplash is a minimal desktop video editor written in Rust with [GPUI](https://gpui.rs).
It has a frame-accurate multi-track timeline, linked audio/video clips,
transparent image overlays, gap management, colour correction (per clip, per
source and with adjustment layers), and a JSON control API so the
timeline can be inspected and edited from scripts or AI agents.

Documentation is in [docs/](docs/README.md), starting with
[docs/architecture.md](docs/architecture.md). Contributor and agent rules are
in [AGENTS.md](AGENTS.md).

## Requirements

* Rust 1.85+ (edition 2024)
* `ffmpeg` and `ffprobe` on `PATH`. Set `$FFMPEG`/`$FFPROBE` to override.
* macOS with the Metal Toolchain (`xcodebuild -downloadComponent MetalToolchain`)
  so GPUI can precompile its shaders. Without it, enable GPUI's `runtime_shaders`
  feature in `crates/app/Cargo.toml`.

## Run

```sh
cargo run -p whiplash --release -- samples/av_30fps.mp4 samples/transparent_circle.png
cargo run -p whiplash --release -- my_project.vproj
```

## Install as a macOS app

```sh
./install.sh                 # builds and installs /Applications/Whiplash.app
```

Run it again to update. The app still uses the `ffmpeg`/`ffprobe` installed on
the system (found on `PATH` or in the Homebrew prefixes).

## Using the editor

| Action | How |
|---|---|
| Import media | Cmd+I, File > Import, drag files onto the window, or pass paths as CLI args |
| Zoom (centred on cursor) | Alt + mouse wheel, or Cmd+= / Cmd+- (Cmd+0 fits the whole project) |
| Scroll | Mouse wheel / trackpad |
| Move playhead | Click or drag in the ruler; Left/Right step 1 frame, Shift+Left/Right step 1 s, Home/End |
| Play / pause | Space |
| Select multiple clips | Drag from empty track space (or a gap) to draw a selection box; hold Shift to add to the selection |
| Move clip | Drag it, also to another track. Snaps to frames and magnetically to clip edges and the playhead (hold Cmd to turn off the magnet) |
| Duplicate clip | Alt+drag it: the copy lands where you drop, the original stays |
| Copy / cut / paste | Cmd+C / Cmd+X / Cmd+V. Paste puts the clips at the playhead on the selected track, overwriting what is there, and moves the playhead to their end |
| Trim | Drag a clip's left or right edge |
| Split | S, Cmd+B or Cmd+K at the playhead |
| Delete clip | Delete / Backspace |
| Separate audio | Right-click a linked video clip > Separate Audio |
| Colour correct | Select a clip and open the Color panel (Cmd+Shift+C, View > Color Panel, the **Color** button, or right-click > Color…): exposure, contrast, highlights, shadows, RGB/R/G/B curves, hue, saturation, lightness, and the same three for colour ranges: six presets (Reds … Magentas) or custom ranges set by hex code, hue strip or eyedropper (**Pick from viewer**). **This clip** grades only that clip; **All clips of this source** grades every clip of the same video or image. |
| Adjustment layer | Cmd+Shift+A, Timeline > Add Adjustment Layer, or right-click a clip: a clip on the track above whose grade applies to everything below it while it covers it. Trim, move and split it like any clip. |
| Close a gap | Click the gap to select it, then press `Delete` / `Backspace` (only that track is affected). `Esc` deselects. |
| Remove gaps | Right-click a gap > Delete Gap / Delete All Gaps / Delete All Gaps in This Track |
| Undo / redo | Cmd+Z / Cmd+Shift+Z |
| New track | Cmd+T or "+ Track" |
| Reorder tracks | Drag a track header up or down |
| Save / open project | Cmd+S / Cmd+O (`.vproj` JSON) |
| Reopen a project | File > Recent Projects (the last 10 opened or saved) |
| Project settings (size, fps, encoding) | Cmd+, , File > Project Settings…, or click the fps/size label in the status bar |
| Export | Cmd+E or File > Export… renders the whole timeline to `.mp4` (`.mov` for ProRes) using the codec, quality and audio bitrate from Project Settings. Runs in the background with progress and Cancel in the status bar. |
| Generate proxies | File > Generate Proxies… (3/4, 1/2, 1/4 or a custom height). Videos that already have one are skipped unless you tick "Recreate existing". Clips on a proxy show a `PROXY` badge. File > Toggle Proxies or the toolbar's **Proxies** button switches to the originals and back without deleting anything. |

## Programmatic control

While the app is running it listens on `/tmp/whiplash.sock` (or
`$WHIPLASH_SOCKET`). Every request runs against the same editor state as
the UI, and the UI updates immediately.

```sh
cargo build -p vectl
V=target/debug/vectl
$V state --summary                      # tracks, clips (frames + timecode), gaps
$V import samples/av_30fps.mp4          # linked A/V clip
$V separate-audio 3
$V move 5 --track 8 --start 2.5s        # frames, "2.5s" or HH:MM:SS:FF
$V trim-end 5 00:00:04:00
$V delete-gaps --track 2
$V settings --width 1280 --height 720 --rate 25   # re-times clips; no args prints settings
$V proxies --scale 0.5                  # or --height 540; --force re-encodes, --cancel stops
$V export final.mp4 --wait              # render the timeline; --overwrite replaces, --cancel stops
$V raw '{"req":"edit","command":{"op":"split_clip","clip":3,"at":90}}'
$V --project edit.vproj import clip.mp4 # offline: edit a project file directly
```

Rust code can use the `timeline` crate directly through `Editor::apply(&Command)`.
See [crates/vectl/README.md](crates/vectl/README.md) for the full CLI reference.

## Tests

```sh
cargo test --workspace
```

The timeline core has tests for frame math, moves, trims, splits, audio
separation, gaps, undo/redo, JSON round trips, and about 25k randomized
commands checked against invariants. The media crate tests run against the
generated files in `samples/`. `vectl` has end-to-end CLI tests.
