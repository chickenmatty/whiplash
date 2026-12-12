# vectl

Command-line control for the Whiplash timeline. Every subcommand maps to
one control-protocol `Request` (see `timeline::protocol`), so an AI agent or a
script can do exactly what the UI does.

## Modes

**Live (default)** — talks to the running app over its Unix socket
(`$WHIPLASH_SOCKET`, default `/tmp/whiplash.sock`, or `--socket PATH`).
Changes show up in the UI immediately and are undoable there.

**Offline** — `--project file.vproj` applies the request to a project file
with the same semantics as the app and saves it atomically (temp file and
rename). A missing file is created on the first edit, using `--fps` (`30`,
`29.97`, `30000/1001`) and `--size WxH`. `undo`/`redo`, `seek`, `play`,
`pause`, `select` and `zoom` need the live app and fail offline.

The response is printed as JSON (`--compact` puts it on one line). The exit
code is `0` on success, `1` if the app or project returned
`{"status":"error",...}`, and `2` for usage, connection or I/O errors.

## Frame arguments

Any frame or duration argument accepts:

| form          | example        | meaning                                     |
|---------------|----------------|---------------------------------------------|
| frames        | `90`, `90f`    | exact frame                                 |
| seconds       | `2.5s`         | rounded to the nearest frame at project fps |
| timecode      | `00:00:02:15`  | `HH:MM:SS:FF` (also `MM:SS:FF`, `SS:FF`)    |

In live mode, `vectl` fetches the state first to learn the frame rate, but
only when an argument needs it.

## Examples

```sh
# Proxies (live: background job, progress in `state`; offline: encodes now)
vectl proxies --scale 0.5          # 3/4 = 0.75, 1/4 = 0.25
vectl proxies --height 540 --media 1 4
vectl proxies --scale 0.5 --force  # re-encode videos that already have one
vectl proxies --cancel             # live only
vectl use-proxies off              # play the originals; proxies stay attached (`on` to switch back)

# Export (live: background job, `--wait` blocks until it ends; offline: renders now)
vectl export final.mp4 --wait     # codec/quality come from `vectl settings`
vectl export final.mp4 --overwrite
vectl export --cancel             # live only
vectl --project edit.vproj export final.mp4 --overwrite

# Inspect
vectl state                       # full JSON (timeline + session)
vectl state --summary             # tracks, clips (frames + timecode), gaps

# Import and place (track defaults to the first one, start to its end)
vectl import ~/clips/a.mp4
vectl import logo.png --track 2 --start 5s
vectl import music.wav --no-place  # register only

# Tracks
vectl add-track --name "Overlay" --index 0
vectl move-track 7 2
vectl mute 7            # --off to unmute
vectl remove-track 7

# Clips (ids come from `state`)
vectl add-clip --track 2 --media 1 --start 00:00:04:00 --source-in 1s --duration 90
vectl move 5 --track 2 --start 90
vectl trim-start 5 100            # move the left edge, right edge fixed
vectl trim-end 5 4s               # exclusive end frame
vectl set-duration 5 45
vectl split 5 120
vectl separate-audio 5
vectl duplicate 5 --track 2 --start 300    # copy; fails on overlap
vectl paste 5 6 --track 2 --start 10s      # copy clips 5 and 6 there, overwriting
vectl delete 5

# Colour correction (values merge with the current grade; --reset starts over)
vectl color 5 --exposure 0.5 --contrast 0.2 --saturation -0.3
vectl color 5 --curve master=0:0.05,0.5:0.55,1:1 --curve red=0:0,1:0.95
vectl color 1 --media --hue -10          # source grade: every clip of media 1
vectl color 5 --range blues:sat=-0.5 --range '#ff8800:hue=10,width=40'
vectl color 5 --range blues:off          # colour ranges: preset, hex or hue in degrees
vectl color 5 --reset                    # remove the clip's grade
vectl adjust --start 3s --duration 2s    # adjustment layer on a new top track
vectl color 12 --saturation=-1           # ...then grade it (id from the outcome)

# Gaps
vectl delete-gap 2 30             # close the gap containing frame 30 on track 2
vectl delete-gaps --track 2       # pack one track from frame 0
vectl delete-gaps                 # every track

# Playback and UI (live only)
vectl seek 10s && vectl play && vectl pause
vectl select 5 6                  # no ids clears the selection
vectl zoom 200
vectl undo && vectl redo

# Files
vectl save ~/edit.vproj
vectl load ~/edit.vproj

# Offline editing of a project file
vectl --project edit.vproj --fps 29.97 --size 1280x720 add-track
vectl -p edit.vproj state --summary

# Raw protocol requests
vectl raw '{"req":"edit","command":{"op":"move_clip","clip":5,"track":2,"start":90}}'
printf '%s\n' '{"req":"play"}' '{"req":"seek","frame":0}' | vectl raw -   # one per line
```

`Batch` makes several edits atomic (one undo step):

```sh
vectl raw '{"req":"edit","command":{"op":"batch","commands":[
  {"op":"split_clip","clip":5,"at":120},{"op":"delete_all_gaps"}]}}'
```
