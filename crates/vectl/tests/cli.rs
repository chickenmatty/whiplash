//! End-to-end tests of the `vectl` binary: offline mode on project files and
//! live mode against a fake control-socket server.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::JoinHandle;

use serde_json::{Value, json};
use timeline::{FrameRate, Request, Response, SessionState, Timeline};

const BIN: &str = env!("CARGO_BIN_EXE_vectl");

/// A fresh, empty temp directory per test.
fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vectl-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn vectl(args: &[&str]) -> Output {
    Command::new(BIN).args(args).env_remove("WHIPLASH_SOCKET").output().unwrap()
}

fn vectl_stdin(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[track_caller]
fn ok_json(o: &Output) -> Value {
    assert!(o.status.success(), "exit {:?}\nstdout: {}\nstderr: {}", o.status, stdout(o), String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn read_project(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn media_info(path: &str, kind: &str, secs: Option<f64>, audio: bool) -> Value {
    json!({
        "path": path, "kind": kind, "duration_seconds": secs,
        "has_video": kind != "audio", "has_audio": audio,
        "width": 1920, "height": 1080, "source_fps": 30.0, "has_alpha": false
    })
}

/// Hand-written project (no internal id counter): two media, one track with
/// clips at [0,30) and [60,90) — a gap at [30,60).
fn write_fixture(dir: &Path) -> PathBuf {
    let p = dir.join("proj.vproj");
    let doc = json!({
        "frame_rate": {"num": 30, "den": 1},
        "width": 1920, "height": 1080,
        "media": [
            {"id": 1, "name": "av.mp4", "info": media_info("/m/av.mp4", "video", Some(10.0), true)},
            {"id": 2, "name": "logo.png", "info": media_info("/m/logo.png", "image", None, false)}
        ],
        "tracks": [
            {"id": 10, "name": "V1", "clips": [
                {"id": 11, "media": 1, "kind": "video", "name": "av.mp4", "start": 0, "duration": 30, "source_in": 0, "linked_audio": true},
                {"id": 12, "media": 2, "kind": "image", "name": "logo.png", "start": 60, "duration": 30, "source_in": 0}
            ]}
        ]
    });
    std::fs::write(&p, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    p
}

fn clips(project: &Value, track_idx: usize) -> Vec<(u64, i64, i64)> {
    project["tracks"][track_idx]["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_u64().unwrap(), c["start"].as_i64().unwrap(), c["duration"].as_i64().unwrap()))
        .collect()
}

// ----------------------------------------------------------------------
// Offline
// ----------------------------------------------------------------------

#[test]
fn offline_add_track_add_clip_move_delete_gaps() {
    let dir = tmpdir("edit");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();

    // add-track returns the new id, which must not collide with existing ids.
    let v = ok_json(&vectl(&["--project", ps, "add-track", "--name", "Overlay", "--index", "0"]));
    assert_eq!(v["status"], "ok");
    assert_eq!(v["outcome"]["result"], "track");
    let new_track = v["outcome"]["track"].as_u64().unwrap();
    assert!(new_track > 12);
    let proj = read_project(&p);
    assert_eq!(proj["tracks"][0]["name"], "Overlay");
    assert_eq!(proj["tracks"].as_array().unwrap().len(), 2);

    // add-clip with seconds and timecode arguments.
    let nt = new_track.to_string();
    let v = ok_json(&vectl(&[
        "-p", ps, "add-clip", "--track", &nt, "--media", "1", "--start", "2s", "--source-in", "00:00:01:00", "--duration", "15",
    ]));
    let new_clip = v["outcome"]["clip"].as_u64().unwrap();
    let proj = read_project(&p);
    let c = &proj["tracks"][0]["clips"][0];
    assert_eq!((c["start"].as_i64(), c["source_in"].as_i64(), c["duration"].as_i64()), (Some(60), Some(30), Some(15)));
    assert_eq!(c["linked_audio"], true);
    assert_eq!(c["id"].as_u64(), Some(new_clip));

    // move the image clip earlier on its track, then to the other track.
    ok_json(&vectl(&["-p", ps, "move", "12", "--track", "10", "--start", "45"]));
    assert_eq!(clips(&read_project(&p), 1), vec![(11, 0, 30), (12, 45, 30)]);

    // delete-gaps on one track.
    let v = ok_json(&vectl(&["-p", ps, "delete-gaps", "--track", "10"]));
    assert_eq!(v["outcome"], json!({"result": "count", "count": 1}));
    assert_eq!(clips(&read_project(&p), 1), vec![(11, 0, 30), (12, 30, 30)]);

    // delete-gaps everywhere packs the overlay track to 0.
    let v = ok_json(&vectl(&["-p", ps, "delete-gaps"]));
    assert_eq!(v["outcome"]["count"], 1);
    assert_eq!(clips(&read_project(&p), 0), vec![(new_clip, 0, 15)]);

    // The saved file is a valid project that loads cleanly.
    let saved = std::fs::read_to_string(&p).unwrap();
    timeline::Editor::from_json(&saved).unwrap();
    // No temp files left behind.
    let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn offline_split_trim_separate_and_delete_gap() {
    let dir = tmpdir("split");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();
    let v = ok_json(&vectl(&["-p", ps, "split", "11", "10"]));
    let right = v["outcome"]["right"].as_u64().unwrap();
    assert_eq!(v["outcome"]["left"], 11);
    ok_json(&vectl(&["-p", ps, "trim-end", "11", "5"]));
    ok_json(&vectl(&["-p", ps, "trim-start", &right.to_string(), "12"]));
    ok_json(&vectl(&["-p", ps, "set-duration", "12", "1s"]));
    let v = ok_json(&vectl(&["-p", ps, "separate-audio", "11"]));
    let audio = v["outcome"]["clip"].as_u64().unwrap();
    let proj = read_project(&p);
    assert_eq!(proj["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(clips(&proj, 0), vec![(11, 0, 5), (right, 12, 18), (12, 60, 30)]);
    assert_eq!(clips(&proj, 1), vec![(audio, 0, 5)]);
    assert_eq!(proj["tracks"][0]["clips"][1]["source_in"], 12);
    let v = ok_json(&vectl(&["-p", ps, "delete-gap", "10", "7"]));
    assert_eq!(v["outcome"]["gap"], json!({"track": 10, "start": 5, "end": 12}));
    ok_json(&vectl(&["-p", ps, "delete", "12"]));
    ok_json(&vectl(&["-p", ps, "remove-track", &proj["tracks"][1]["id"].to_string()]));
    let proj = read_project(&p);
    assert_eq!(clips(&proj, 0), vec![(11, 0, 5), (right, 5, 18)]);
    assert_eq!(proj["tracks"].as_array().unwrap().len(), 1);
}

#[test]
fn offline_use_proxies() {
    let dir = tmpdir("useproxies");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();
    ok_json(&vectl(&["-p", ps, "use-proxies", "off"]));
    assert_eq!(read_project(&p)["use_proxies"], json!(false));
    assert!(stdout(&vectl(&["-p", ps, "state", "--summary"])).contains("Proxies: off"));
    ok_json(&vectl(&["-p", ps, "use-proxies", "on"]));
    assert!(read_project(&p).get("use_proxies").is_none());
    assert!(!vectl(&["-p", ps, "use-proxies", "maybe"]).status.success());
}

#[test]
fn offline_color_and_adjustment_layers() {
    let dir = tmpdir("color");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();
    // Values merge with what is there; negative numbers need no `=`.
    ok_json(&vectl(&["-p", ps, "color", "11", "--exposure", "0.5", "--saturation", "-0.25"]));
    ok_json(&vectl(&["-p", ps, "color", "11", "--hue", "20", "--curve", "master=0:0.1,1:0.9"]));
    let doc = read_project(&p);
    let cc = &doc["tracks"][0]["clips"][0]["color"];
    assert_eq!(cc, &json!({"exposure":0.5,"saturation":-0.25,"hue":20.0,
        "curves":{"master":[{"x":0.0,"y":0.1},{"x":1.0,"y":0.9}]}}));
    // The source grade lives on the media item.
    ok_json(&vectl(&["-p", ps, "color", "2", "--media", "--lightness", "0.1"]));
    let doc = read_project(&p);
    let l = doc["media"][1]["color"]["lightness"].as_f64().unwrap();
    assert!((l - 0.1).abs() < 1e-6, "{l}");
    // Colour ranges: a preset, a custom one from a hex colour, then removal.
    ok_json(&vectl(&["-p", ps, "color", "11", "--range", "blues:sat=-0.5", "--range", "#ff0000:hue=10,width=40"]));
    let doc = read_project(&p);
    assert_eq!(doc["tracks"][0]["clips"][0]["color"]["colors"],
        json!([{"target":"blues","saturation":-0.5},{"target":{"hue":0.0,"width":40.0},"hue":10.0}]));
    let summary = stdout(&vectl(&["-p", ps, "state", "--summary"]));
    assert!(summary.contains("blues [sat -0.50]"), "{summary}");
    ok_json(&vectl(&["-p", ps, "color", "11", "--range", "blues:off", "--range", "0:off"]));
    assert!(read_project(&p)["tracks"][0]["clips"][0]["color"].get("colors").is_none());
    let before = std::fs::read_to_string(&p).unwrap();
    for bad in ["purples:sat=1", "reds:width=40", "#808080:sat=1", "reds:sat=2"] {
        assert!(!vectl(&["-p", ps, "color", "11", "--range", bad]).status.success(), "{bad}");
    }
    assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
    // --reset starts over; an identity grade disappears from the file.
    ok_json(&vectl(&["-p", ps, "color", "11", "--reset"]));
    assert!(read_project(&p)["tracks"][0]["clips"][0].get("color").is_none());
    // Out of range values are refused and the file is untouched.
    let before = std::fs::read_to_string(&p).unwrap();
    let o = vectl(&["-p", ps, "color", "11", "--exposure", "9"]);
    assert!(!o.status.success());
    let o = vectl(&["-p", ps, "color", "11", "--curve", "purple=0:0,1:1"]);
    assert!(!o.status.success());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
    // An adjustment layer on a new top track, then graded.
    let out = ok_json(&vectl(&["-p", ps, "adjust", "--start", "1s", "--duration", "15"]));
    let clip = out["outcome"]["clip"].as_u64().unwrap();
    ok_json(&vectl(&["-p", ps, "color", &clip.to_string(), "--saturation=-1"]));
    let doc = read_project(&p);
    assert_eq!(doc["tracks"][0]["name"], "Adjustment 1");
    let adj = &doc["tracks"][0]["clips"][0];
    assert_eq!((adj["kind"].as_str(), adj["start"].as_i64(), adj["duration"].as_i64()), (Some("adjustment"), Some(30), Some(15)));
    assert_eq!(adj["color"], json!({"saturation":-1.0}));
    let summary = stdout(&vectl(&["-p", ps, "state", "--summary"]));
    assert!(summary.contains("adjst") && summary.contains("color saturation -1.00"), "{summary}");
}

#[test]
fn offline_state_summary() {
    let dir = tmpdir("summary");
    let p = write_fixture(&dir);
    let o = vectl(&["-p", p.to_str().unwrap(), "state", "--summary"]);
    assert!(o.status.success());
    let s = stdout(&o);
    assert!(s.contains("Project 1920x1080 @ 30/1 fps"), "{s}");
    assert!(s.contains("duration 90 frames (00:00:03:00)"), "{s}");
    assert!(s.contains("track 10 \"V1\""), "{s}");
    // Clip rows: id, kind, start, end, duration, timecodes, linked flag.
    let row11 = s.lines().find(|l| l.trim_start().starts_with("11 ")).expect(&s);
    for needle in ["video", " 0 ", " 30 ", "00:00:00:00", "00:00:01:00", "yes", "av.mp4"] {
        assert!(row11.contains(needle), "{needle:?} missing from {row11:?}");
    }
    let row12 = s.lines().find(|l| l.trim_start().starts_with("12 ")).expect(&s);
    assert!(row12.contains("image") && row12.contains(" 60 ") && row12.contains(" 90 ") && row12.contains(" no "), "{row12}");
    assert!(s.contains("[30, 60) 30 frame(s)"), "gap missing: {s}");
    assert!(s.contains("video+a"), "{s}");
    // State is read-only: the hand-written file is not rewritten.
    assert!(!std::fs::read_to_string(&p).unwrap().contains("next_id"));

    // Plain `state` prints the JSON response.
    let v = ok_json(&vectl(&["-p", p.to_str().unwrap(), "state"]));
    assert_eq!(v["status"], "state");
    assert_eq!(v["timeline"]["tracks"][0]["clips"][1]["id"], 12);
}

#[test]
fn offline_failures_exit_nonzero_and_leave_file_untouched() {
    let dir = tmpdir("fail");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();
    let before = std::fs::read_to_string(&p).unwrap();
    for args in [
        vec!["move", "12", "--track", "10", "--start", "10"], // overlap
        vec!["split", "11", "0"],
        vec!["delete", "999"],
        vec!["undo"],
        vec!["redo"],
        vec!["seek", "10"],
        vec!["play"],
        vec!["pause"],
        vec!["select", "11"],
        vec!["zoom", "100"],
        vec!["delete-gap", "10", "0"],
    ] {
        let mut full = vec!["-p", ps];
        full.extend(&args);
        let o = vectl(&full);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", stdout(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["status"], "error", "{args:?}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), before, "{args:?} changed the file");
    }
    let o = vectl(&["-p", ps, "seek", "1"]);
    assert!(stdout(&o).contains("requires the live app"));
    // Bad arguments are usage errors (exit 2), not edits.
    assert_eq!(vectl(&["-p", ps, "seek", "abc"]).status.code(), Some(2));
    assert_eq!(vectl(&["-p", ps, "raw", "{not json"]).status.code(), Some(2));
    // An invalid project file is reported, not overwritten.
    std::fs::write(&p, "{\"frame_rate\":1}").unwrap();
    let o = vectl(&["-p", ps, "add-track"]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"frame_rate\":1}");
}

#[test]
fn offline_creates_new_project_with_rate_and_size() {
    let dir = tmpdir("create");
    let p = dir.join("new.vproj");
    let ps = p.to_str().unwrap();
    // Read-only commands don't create the file.
    ok_json(&vectl(&["-p", ps, "state"]));
    assert!(!p.exists());
    ok_json(&vectl(&["-p", ps, "--fps", "29.97", "--size", "1280x720", "add-track"]));
    let proj = read_project(&p);
    assert_eq!(proj["frame_rate"], json!({"num": 30000, "den": 1001}));
    assert_eq!((proj["width"].as_u64(), proj["height"].as_u64()), (Some(1280), Some(720)));
    // Creation options are ignored once the file exists.
    ok_json(&vectl(&["-p", ps, "--fps", "25", "add-track"]));
    assert_eq!(read_project(&p)["frame_rate"]["num"], 30000);
    // fps given as a ratio.
    let p2 = dir.join("ratio.vproj");
    ok_json(&vectl(&["-p", p2.to_str().unwrap(), "--fps", "24000/1001", "add-track"]));
    assert_eq!(read_project(&p2)["frame_rate"], json!({"num": 24000, "den": 1001}));
}

#[test]
fn offline_seconds_use_project_rate() {
    let dir = tmpdir("ntsc");
    let p = dir.join("ntsc.vproj");
    let ps = p.to_str().unwrap();
    let doc = json!({
        "frame_rate": {"num": 30000, "den": 1001}, "width": 1920, "height": 1080,
        "media": [{"id": 1, "name": "logo.png", "info": media_info("/m/logo.png", "image", None, false)}],
        "tracks": [{"id": 2, "name": "V1", "clips": []}]
    });
    std::fs::write(&p, doc.to_string()).unwrap();
    // 10 s at 29.97 = 299.7 frames -> nearest frame 300; 1.5 s = 44.955 -> 45
    ok_json(&vectl(&["-p", ps, "add-clip", "--track", "2", "--media", "1", "--start", "10s", "--duration", "1.5s"]));
    let (_, start, dur) = clips(&read_project(&p), 0)[0];
    assert_eq!((start, dur), (300, 45));
}

#[test]
fn offline_raw_and_stdin() {
    let dir = tmpdir("raw");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();
    let v = ok_json(&vectl(&["-p", ps, "raw", r#"{"req":"edit","command":{"op":"move_clip","clip":12,"track":10,"start":30}}"#]));
    assert_eq!(v["status"], "ok");
    assert_eq!(clips(&read_project(&p), 0)[1], (12, 30, 30));

    let input = concat!(
        r#"{"req":"edit","command":{"op":"add_track","name":"A"}}"#, "\n",
        "\n",
        r#"{"req":"edit","command":{"op":"batch","commands":[{"op":"split_clip","clip":11,"at":15},{"op":"delete_clip","clip":11}]}}"#, "\n",
        r#"{"req":"state"}"#, "\n",
    );
    let o = vectl_stdin(&["-p", ps, "--compact", "raw", "-"], input);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let lines: Vec<Value> = stdout(&o).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["outcome"]["result"], "track");
    assert_eq!(lines[1]["outcome"]["result"], "batch");
    assert_eq!(lines[2]["status"], "state");
    let proj = read_project(&p);
    assert_eq!(proj["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(clips(&proj, 0).len(), 2); // right half + image

    // A failing line makes the exit code non-zero but earlier lines stick.
    let input = concat!(
        r#"{"req":"edit","command":{"op":"add_track"}}"#, "\n",
        r#"{"req":"edit","command":{"op":"delete_clip","clip":424242}}"#, "\n",
    );
    let o = vectl_stdin(&["-p", ps, "raw", "-"], input);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(read_project(&p)["tracks"].as_array().unwrap().len(), 3);
}

#[test]
fn offline_save_and_load() {
    let dir = tmpdir("saveload");
    let p = write_fixture(&dir);
    let ps = p.to_str().unwrap();
    let copy = dir.join("copy.vproj");
    ok_json(&vectl(&["-p", ps, "save", copy.to_str().unwrap()]));
    let copied = read_project(&copy);
    assert_eq!(clips(&copied, 0), clips(&read_project(&p), 0));
    ok_json(&vectl(&["-p", ps, "delete", "11"]));
    assert_eq!(clips(&read_project(&p), 0).len(), 1);
    ok_json(&vectl(&["-p", ps, "load", copy.to_str().unwrap()]));
    assert_eq!(clips(&read_project(&p), 0).len(), 2);
}

#[test]
fn offline_import_failure_leaves_file_untouched() {
    // Probe success is the media crate's business; here we only check that
    // a failing import (missing file) is an error and doesn't touch the
    // project.
    let dir = tmpdir("import");
    let p = write_fixture(&dir);
    let before = std::fs::read_to_string(&p).unwrap();
    let missing = dir.join("does-not-exist.mp4");
    let o = vectl(&["-p", p.to_str().unwrap(), "import", missing.to_str().unwrap()]);
    assert!(!o.status.success());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
}

// ----------------------------------------------------------------------
// Live mode against a fake server
// ----------------------------------------------------------------------

/// Serves one connection: answers `state` with a 25 fps timeline, `undo`
/// with an error and everything else with ok. Returns the raw request lines.
fn fake_server(socket: &Path) -> JoinHandle<Vec<String>> {
    fake_server_n(socket, 1)
}

/// Like [`fake_server`] but serves `connections` connections one after the
/// other (one per `vectl` invocation), recording every request.
fn fake_server_n(socket: &Path, connections: usize) -> JoinHandle<Vec<String>> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..connections {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                assert!(line.ends_with('\n'), "request not newline-terminated: {line:?}");
                assert_eq!(line.matches('\n').count(), 1, "request spans several lines: {line:?}");
                let req: Request = serde_json::from_str(line.trim_end()).unwrap();
                let resp = match req {
                    Request::State => Response::State {
                        timeline: Box::new(Timeline::new(FrameRate::fps(25), 640, 360)),
                        session: SessionState {
                            playhead: 7,
                            pixels_per_second: 100.0,
                            revision: 3,
                            last_export: Some(timeline::protocol::ExportResult { path: "/o.mp4".into(), ok: true, error: None }),
                            ..Default::default()
                        },
                    },
                    Request::Undo => Response::error("nothing to undo"),
                    Request::Edit { .. } => Response::outcome(timeline::Outcome::Count { count: 2 }),
                    _ => Response::ok(),
                };
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                writer.write_all(out.as_bytes()).unwrap();
                seen.push(line.trim_end().to_string());
            }
        }
        seen
    })
}

fn sock(name: &str) -> PathBuf {
    // Keep socket paths short (macOS limit is 104 bytes).
    PathBuf::from(format!("/tmp/vectl-{}-{name}.sock", std::process::id()))
}

fn parsed(lines: &[String]) -> Vec<Value> {
    lines.iter().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn live_framing_and_seconds_resolution() {
    let s = sock("seek");
    let server = fake_server(&s);
    let o = vectl(&["--socket", s.to_str().unwrap(), "seek", "2s"]);
    let v = ok_json(&o);
    assert_eq!(v, json!({"status": "ok"}));
    let seen = parsed(&server.join().unwrap());
    // Fetches the rate first (25 fps), then seeks to 50, on one connection.
    assert_eq!(seen, vec![json!({"req": "state"}), json!({"req": "seek", "frame": 50})]);
    let _ = std::fs::remove_file(&s);
}

#[test]
fn live_plain_frames_need_no_state_roundtrip() {
    let s = sock("edit");
    let server = fake_server(&s);
    let v = ok_json(&vectl(&["--socket", s.to_str().unwrap(), "move", "5", "--track", "2", "--start", "90"]));
    assert_eq!(v["outcome"], json!({"result": "count", "count": 2}));
    let seen = parsed(&server.join().unwrap());
    assert_eq!(seen, vec![json!({"req":"edit","command":{"op":"move_clip","clip":5,"track":2,"start":90}})]);
    let _ = std::fs::remove_file(&s);
}

#[test]
fn live_error_response_exits_nonzero() {
    let s = sock("undo");
    let server = fake_server(&s);
    let o = vectl(&["--socket", s.to_str().unwrap(), "undo"]);
    assert_eq!(o.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v, json!({"status": "error", "message": "nothing to undo"}));
    assert_eq!(parsed(&server.join().unwrap()), vec![json!({"req": "undo"})]);
    let _ = std::fs::remove_file(&s);
}

#[test]
fn live_summary_and_env_socket() {
    let s = sock("summary");
    let server = fake_server(&s);
    let o = Command::new(BIN).args(["state", "--summary"]).env("WHIPLASH_SOCKET", &s).output().unwrap();
    assert!(o.status.success());
    let out = stdout(&o);
    assert!(out.contains("640x360 @ 25/1 fps"), "{out}");
    assert!(out.contains("playhead 7"), "{out}");
    assert!(out.contains("revision 3"), "{out}");
    assert_eq!(parsed(&server.join().unwrap()), vec![json!({"req": "state"})]);
    let _ = std::fs::remove_file(&s);
}

#[test]
fn live_raw_stdin_uses_one_connection() {
    let s = sock("raw");
    let server = fake_server(&s);
    let input = "{\"req\":\"play\"}\n{\"req\":\"select\",\"clips\":[1,2]}\n{\"req\":\"undo\"}\n{\"req\":\"pause\"}\n";
    let o = vectl_stdin(&["--socket", s.to_str().unwrap(), "--compact", "raw", "-"], input);
    assert_eq!(o.status.code(), Some(1), "undo error must make the exit code non-zero");
    assert_eq!(stdout(&o).lines().count(), 4);
    let seen = parsed(&server.join().unwrap());
    assert_eq!(
        seen,
        vec![json!({"req":"play"}), json!({"req":"select","clips":[1,2]}), json!({"req":"undo"}), json!({"req":"pause"})]
    );
    let _ = std::fs::remove_file(&s);
}

#[test]
fn live_relative_paths_are_made_absolute() {
    let s = sock("paths");
    let server = fake_server(&s);
    let dir = tmpdir("paths");
    let o = Command::new(BIN)
        .current_dir(&dir)
        .args(["--socket", s.to_str().unwrap(), "import", "clip.mp4", "--track", "3", "--start", "00:00:01:00"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let seen = parsed(&server.join().unwrap());
    assert_eq!(seen[0], json!({"req": "state"}));
    let imp = &seen[1];
    assert_eq!(imp["req"], "import");
    assert_eq!((imp["track"].as_u64(), imp["start"].as_i64(), imp["place"].as_bool()), (Some(3), Some(25), Some(true)));
    let path = PathBuf::from(imp["path"].as_str().unwrap());
    assert!(path.is_absolute() && path.ends_with("clip.mp4"), "{path:?}");
    let _ = std::fs::remove_file(&s);
}

#[test]
fn live_connection_failure() {
    let o = vectl(&["--socket", "/tmp/vectl-definitely-not-there.sock", "state"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("cannot connect"));
}

// ----------------------------------------------------------------------
// Export
// ----------------------------------------------------------------------

fn sample(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples").join(name).to_string_lossy().into_owned()
}

#[test]
fn offline_export_renders_the_project_and_protects_existing_files() {
    let dir = tmpdir("export");
    let proj = dir.join("p.vproj");
    let (p, out) = (proj.to_str().unwrap(), dir.join("out.mp4"));
    let o = vectl(&["-p", p, "--size", "320x180", "import", &sample("video_only_25fps.mp4"), "--compact"]);
    ok_json(&o);
    let before = std::fs::read_to_string(&proj).unwrap();

    let o = vectl(&["-p", p, "export", out.to_str().unwrap()]);
    assert_eq!(ok_json(&o), json!({"status": "ok"}));
    assert_eq!(std::fs::read_to_string(&proj).unwrap(), before, "exporting doesn't change the project");
    let probe = Command::new(media::ffprobe_path())
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=width,height,nb_read_frames", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "320,180,120");

    // Refuses to replace the file unless told to.
    std::fs::write(&out, b"keep me").unwrap();
    let o = vectl(&["-p", p, "export", out.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(stdout(&o).contains("already exists"));
    assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
    ok_json(&vectl(&["-p", p, "export", out.to_str().unwrap(), "--overwrite"]));
    assert!(std::fs::metadata(&out).unwrap().len() > 1000);
}

#[test]
fn offline_export_of_an_empty_project_fails_cleanly() {
    let dir = tmpdir("export-empty");
    let proj = dir.join("p.vproj");
    let out = dir.join("out.mp4");
    let o = vectl(&["-p", proj.to_str().unwrap(), "export", out.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("empty"), "{}", stdout(&o));
    assert!(!out.exists() && !proj.exists());
    // Live-only subcommands say so offline.
    let o = vectl(&["-p", proj.to_str().unwrap(), "export", "--cancel"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("requires the live app"));
}

#[test]
fn live_export_requests() {
    let s = sock("export");
    let server = fake_server_n(&s, 3);
    let dir = tmpdir("export-live");
    let run = |args: &[&str]| {
        Command::new(BIN)
            .current_dir(&dir)
            .args(["--socket", s.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap()
    };
    ok_json(&run(&["export", "out.mp4", "--overwrite"]));
    ok_json(&run(&["export", "--cancel"]));
    let o = run(&["export", "--wait", "b.mp4"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("exported /o.mp4"));
    let o = run(&["export"]);
    assert_eq!(o.status.code(), Some(2), "a path is required unless cancelling");
    let seen = parsed(&server.join().unwrap());
    let out = dir.canonicalize().unwrap().join("out.mp4");
    assert_eq!(seen[0], json!({"req": "export", "path": out, "overwrite": true}), "relative paths are made absolute");
    assert_eq!(seen[1], json!({"req": "cancel_export"}));
    assert_eq!(seen[2]["req"], "export");
    assert_eq!(seen[2]["overwrite"], false);
    assert_eq!(seen[3], json!({"req": "state"}), "--wait polls the state until the export ends");
    let _ = std::fs::remove_file(&s);
}
