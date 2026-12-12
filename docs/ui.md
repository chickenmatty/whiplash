# UI (`crates/app`)

The GPUI binary is `whiplash`. Usage: `whiplash [media files… | project.vproj]`.

## Modules

| File | Responsibility |
|---|---|
| `main.rs` | Actions, key bindings, menus, toolbar, root view, file drops, CLI args |
| `state.rs` | `AppState`: `Editor`, playhead, playback, selection, zoom/scroll, media services, import/save/load. `AppState::apply` is the only edit path. |
| `timeline_view.rs` | Ruler, track headers and clip lanes painted on one canvas; hit testing, drag/trim/snap, marquee selection, gaps |
| `ruler.rs` | Adaptive tick step and label selection (unit-tested) |
| `preview.rs` | Layered compositing of visible tracks at the playhead |
| `context_menu.rs` | Right-click overlay menus |
| `settings_view.rs` | Project Settings sheet |
| `color_panel.rs` | Color panel: grade of the selected clip, its source or an adjustment layer; Add Adjustment Layer |
| `recent.rs` | File > Recent Projects: the stored list and its submenu |
| `export.rs` | File > Export…: save panel, background export job, toolbar progress |
| `proxies.rs` | Generate Proxies dialog, background proxy job, proxy-or-original resolver |
| `control.rs` | Unix-socket control server |
| `images.rs` | `Arc<RenderImage>` cache per decoded frame, freed with `cx.drop_image` |
| `theme.rs` | Colours and layout constants |

## Layout

The preview is on top. Below it, the status bar shows: play button, timecode,
frame number, duration, fps and size (click to open settings), zoom, Color
panel toggle, alpha grid toggle, status message and project name. The Color
panel, when open, is a full-height sidebar on the right. The timeline is at the bottom:
ruler, track headers (name, **M**ute, **H**ide) and clip lanes.

Clip colours: blue = video with linked audio (with a link icon and a green
audio strip), purple = video only, green = audio, orange = image. Selected
clips get a white outline; the selected track's lane is tinted. Adjustment
layers are magenta with vertical bands. A cyan `COLOR` badge marks clips
graded by their own or their source's correction (adjustment layers with a
correction have it too).

## Interactions

| Action | Input |
|---|---|
| Zoom around the cursor | `Alt` + wheel; `Cmd =` / `Cmd -`; `Cmd 0` zooms to fit |
| Scroll | wheel / trackpad (`Shift` + wheel scrolls horizontally) |
| Seek | click or drag in the ruler; `←`/`→` one frame, `Shift ←/→` one second, `Home`/`End` |
| Play / pause | `Space` |
| Select | click a clip; `Shift`-click to toggle; `Cmd A` selects all |
| Marquee select | drag from empty track space or a gap; `Shift` adds to the selection |
| Move clip | drag its body (also to another track) |
| Duplicate clip | `Alt`-drag its body: a `+` label and copy cursor show while `Alt` is held (checked again on release), the original stays put. Dropping onto an occupied range fails like a move (`DuplicateClip`). |
| Copy / cut / paste | `Cmd C` / `Cmd X` / `Cmd V` (also in Edit). Copy keeps the selected clips' arrangement (offsets in time and tracks, relative to the earliest clip and top-most track). Paste places it at the playhead on the selected track (tracks below it for multi-track copies, created if missing), **overwriting** what it covers: covered clips are removed, partly covered ones trimmed or split. One undo step (`PasteClips`). The pasted clips become the selection and the playhead moves to their end. The clipboard is in-app only and is cleared when a project is opened or the frame rate changes. |
| Trim | drag a clip's left or right edge (6 px hot zone) |
| Snap | always to whole frames; magnetically to clip edges and the playhead within 8 px (yellow line). Hold `Cmd` to turn the magnet off. |
| Split | `S` or `Cmd K` at the playhead (selected clips, or the clip under the playhead on the selected track) |
| Delete clips | `Delete` / `Backspace` |
| Select a gap | click it (no drag); it gets a white outline. `Esc`, clicking elsewhere, or selecting clips deselects it. |
| Close a gap | select it, then `Delete` / `Backspace` (only that track shifts) |
| Clip menu | right-click: Separate Audio (linked clips only), Split at Playhead, Color… (opens the Color panel on it), Add Adjustment Layer Above, Delete Clip |
| Color panel | `Cmd Shift C`, View > Color Panel, or the toolbar's **Color**. Shows the first selected video, image or adjustment-layer clip. For a video or image, **This clip** edits the clip's grade (`SetClipColor`) and **All N clips of this source** the source's (`SetMediaColor`, applied to every clip of that media before each clip's own). **Use for all clips of this source** moves the clip's grade to the source (one undo step). Light: Exposure, Contrast, Highlights, Shadows; Curves: RGB/R/G/B tabs (a `•` marks a changed curve); Color: Hue, Saturation, Lightness. Color ranges: swatches for the six presets (a dot marks a changed one), the custom ranges and **+ Custom**; below them Hue, Saturation and Lightness of the selected range. A custom range also has a hue strip (click or drag to move its centre, the unselected hues are dimmed), a hex field (click, type `#rrggbb` or `#rgb`, Enter applies, Esc cancels; key context `ColorHex`), **Pick from viewer** (the viewer gets a crosshair; a click samples the top opaque picture with its grades but without colour ranges and centres the range on that hue; Esc cancels), Width and **Remove**. With a preset selected, **Pick a custom colour from the viewer** creates a custom range from the click. A grey pick or hex is refused (it has no hue). Drag a slider (it snaps to 0 near the middle), double-click it to reset. In the curve, click to add a point (up to 16), drag to move it, double- or right-click to remove it. The preview follows a drag live; releasing applies one command, so each drag is one undo step. **Reset** clears the shown grade. |
| Adjustment layer | `Cmd Shift A`, Timeline > Add Adjustment Layer, the clip menu, or the Color panel. Covers the selected clips (or 5 s at the playhead) on the track just above them if that range is free and the track holds only adjustment layers, else on a new track inserted above them; then selects it and opens the Color panel. Its grade applies to every picture on the visible tracks below while it covers them. |
| Gap menu | right-click (also selects the gap): Delete Gap, Delete All Gaps, Delete All Gaps in This Track |
| Empty lane menu | right-click: Add Track, Delete Track |
| Import | `Cmd I`, File > Import, drag and drop, or CLI args |
| Project | `Cmd S` save, `Cmd Shift S` save as, `Cmd O` open |
| Recent projects | File > Recent Projects lists the last 10 projects opened or saved (from the UI or the socket), newest first, with Clear Menu. An entry whose file is gone is dropped when picked. Stored in `~/Library/Application Support/Whiplash/recent-projects.json` (`$WHIPLASH_RECENT` overrides). |
| Settings | `Cmd ,`, File > Project Settings…, or click the fps label |
| Export | `Cmd E` or File > Export… asks where to save (named after the project, with the codec's extension: `.mp4`, `.mov` for ProRes) and renders in the background. Progress and Cancel appear in the status bar; File > Cancel Export also stops it. Settings come from Project Settings; the document is snapshotted when the export starts, so editing meanwhile is safe. |
| Proxies | File > Generate Proxies… (3/4, 1/2, 1/4, or a custom height in px). The dialog shows how many videos already have a proxy and what happens to each file; those are skipped unless **Recreate existing** is on. Progress, the number created so far, and Cancel appear in the status bar; File > Cancel Proxy Generation also stops it. Clips playing from a proxy show an amber `PROXY` badge in their top-right corner. File > Toggle Proxies, or the toolbar's **Proxies** button (shown once a video has a proxy; highlighted while proxies are in use), switches to the original files and back without deleting or detaching anything (`SetUseProxies`, saved with the project, one undo step). |
| Undo / redo | `Cmd Z` / `Cmd Shift Z` |
| New track | `Cmd T` or "+ Track" |
| Reorder tracks | drag a track header up or down; a blue line shows where it will land (one undo step, `MoveTrack`) |

## Implementation notes

* **Painting:** the ruler and lanes are one `canvas`. `build_scene` makes a
  display list (quads, text, images, lines) in prepaint, and it is painted in
  paint. Anything outside the viewport is skipped.
* **Ruler:** major steps run 1/2/5/10 frames, then 1 s … 2 h, picked so labels
  are at least 80 px apart. From 40 px per frame, the ruler shows numbered
  frame cells and clips show one exact thumbnail per frame.
* **Drags** are tracked as `Drag::{Scrub, Clip, Marquee, Track}`. Mouse-move and
  mouse-up are registered globally so a drag keeps working outside the
  timeline. A clip drag becomes an edit (`MoveClip`/`TrimStart`/`TrimEnd`,
  or `DuplicateClip` with `Alt`) only on release. If that edit fails, the clip stays where it was and the
  status bar shows the reason.
* **Marquee** corners are stored in content coordinates (seconds, y from
  track 0), so the box stays anchored while the view auto-scrolls.
* **Key contexts:** editor shortcuts are bound with
  `!ProjectSettings && !ProxyDialog && !ColorHex`, so the dialogs' fields receive digits,
  Backspace and Escape. GPUI resolves
  key bindings *before* key-down listeners. A new text-entry surface needs its
  own key context, added to that predicate.
* **Playhead and frame rate:** `AppState` remembers which rate the playhead
  is expressed in and converts it whenever the document's rate changes
  (settings, undo, load).
* **Media readiness:** media callbacks send on a bounded(1) channel. A
  foreground task drains it and calls `cx.notify()`, so a burst of callbacks
  causes one redraw.
* **Colour in the preview:** each layer's frame is graded on the CPU with
  `media::color::grade_frame` and the corrections from
  `Timeline::grades_at`, through `GradeCache` (keyed by frame and
  corrections, so a paused preview isn't regraded every render). During a
  Color panel drag, `color_panel::display_timeline` applies the uncommitted
  value to a scratch copy of the document for the preview only. Timeline
  thumbnails are not graded.
* **Proxies:** preview frames and thumbnails ask `ProxyResolver::picture_path`
  for the file to decode. It returns the proxy only if proxies are in use
  (`ProxyResolver::enabled`, kept in step with `Timeline::use_proxies` by
  `after_document_change`) and the file exists, and
  caches that check for 1 s, so a deleted proxy falls back to the original
  within a second. Waveforms and audio always use the original. The job runs
  on its own thread and attaches each finished proxy with
  `Command::SetMediaProxy` (one undo step per file).
* **Robustness:** media services are created lazily, and a panic while
  creating one disables that feature instead of crashing the app.
