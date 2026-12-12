//! JSON shapes of Command / Request / Response and the project format.

mod common;
use ::timeline::*;
use common::*;
use serde_json::{json, Value};

#[track_caller]
fn round_trip<T>(v: &T, expected: Value)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let got = serde_json::to_value(v).unwrap();
    assert_eq!(got, expected);
    let back: T = serde_json::from_value(expected).unwrap();
    assert_eq!(&back, v);
}

#[test]
fn command_shapes() {
    round_trip(&Command::MoveClip { clip: ClipId(5), track: TrackId(2), start: 90 }, json!({"op":"move_clip","clip":5,"track":2,"start":90}));
    round_trip(&Command::SeparateAudio { clip: ClipId(4) }, json!({"op":"separate_audio","clip":4}));
    round_trip(&Command::DeleteAllGaps, json!({"op":"delete_all_gaps"}));
    round_trip(&Command::DeleteGap { track: TrackId(1), frame: 12 }, json!({"op":"delete_gap","track":1,"frame":12}));
    round_trip(&Command::DeleteAllGapsInTrack { track: TrackId(1) }, json!({"op":"delete_all_gaps_in_track","track":1}));
    round_trip(&Command::TrimStart { clip: ClipId(3), start: 7 }, json!({"op":"trim_start","clip":3,"start":7}));
    round_trip(&Command::TrimEnd { clip: ClipId(3), end: 70 }, json!({"op":"trim_end","clip":3,"end":70}));
    round_trip(&Command::SetDuration { clip: ClipId(3), duration: 8 }, json!({"op":"set_duration","clip":3,"duration":8}));
    round_trip(&Command::SplitClip { clip: ClipId(3), at: 33 }, json!({"op":"split_clip","clip":3,"at":33}));
    round_trip(&Command::DeleteClip { clip: ClipId(3) }, json!({"op":"delete_clip","clip":3}));
    round_trip(&Command::RemoveTrack { track: TrackId(9) }, json!({"op":"remove_track","track":9}));
    round_trip(&Command::MoveTrack { track: TrackId(9), index: 0 }, json!({"op":"move_track","track":9,"index":0}));
    round_trip(&Command::SetTrackMuted { track: TrackId(9), muted: true }, json!({"op":"set_track_muted","track":9,"muted":true}));
    round_trip(&Command::SetTrackHidden { track: TrackId(9), hidden: false }, json!({"op":"set_track_hidden","track":9,"hidden":false}));
    round_trip(
        &Command::AddClip { track: TrackId(1), media: MediaId(2), start: 0, source_in: 10, duration: Some(20) },
        json!({"op":"add_clip","track":1,"media":2,"start":0,"source_in":10,"duration":20}),
    );
    round_trip(
        &Command::AddTrack { name: Some("V2".into()), index: Some(1) },
        json!({"op":"add_track","name":"V2","index":1}),
    );
    round_trip(
        &Command::Batch { commands: vec![Command::DeleteAllGaps, Command::DeleteClip { clip: ClipId(1) }] },
        json!({"op":"batch","commands":[{"op":"delete_all_gaps"},{"op":"delete_clip","clip":1}]}),
    );
    round_trip(
        &Command::AddMedia { info: png_alpha() },
        json!({"op":"add_media","info":{
            "path":"/media/circle.png","kind":"image","duration_seconds":null,"has_video":true,
            "has_audio":false,"width":512,"height":512,"source_fps":null,"has_alpha":true}}),
    );
}

#[test]
fn command_optional_fields_default() {
    let c: Command = serde_json::from_value(json!({"op":"add_clip","track":1,"media":2,"start":30})).unwrap();
    assert_eq!(c, Command::AddClip { track: TrackId(1), media: MediaId(2), start: 30, source_in: 0, duration: None });
    let c: Command = serde_json::from_value(json!({"op":"add_track"})).unwrap();
    assert_eq!(c, Command::AddTrack { name: None, index: None });
}

#[test]
fn command_rejects_garbage() {
    for bad in [
        json!({"op":"nope"}),
        json!({"op":"move_clip","clip":5}),
        json!({"op":"move_clip","clip":"five","track":1,"start":0}),
        json!({"clip":5}),
    ] {
        assert!(serde_json::from_value::<Command>(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn request_shapes() {
    round_trip(
        &Request::Edit { command: Command::MoveClip { clip: ClipId(5), track: TrackId(2), start: 90 } },
        json!({"req":"edit","command":{"op":"move_clip","clip":5,"track":2,"start":90}}),
    );
    round_trip(
        &Request::Import { path: "/clips/a.mp4".into(), track: Some(TrackId(1)), start: Some(0), place: true },
        json!({"req":"import","path":"/clips/a.mp4","track":1,"start":0,"place":true}),
    );
    round_trip(&Request::State, json!({"req":"state"}));
    round_trip(&Request::Undo, json!({"req":"undo"}));
    round_trip(&Request::Redo, json!({"req":"redo"}));
    round_trip(&Request::Play, json!({"req":"play"}));
    round_trip(&Request::Pause, json!({"req":"pause"}));
    round_trip(&Request::Seek { frame: 42 }, json!({"req":"seek","frame":42}));
    round_trip(&Request::Select { clips: vec![ClipId(1), ClipId(2)] }, json!({"req":"select","clips":[1,2]}));
    round_trip(&Request::Save { path: "/p.vproj".into() }, json!({"req":"save","path":"/p.vproj"}));
    round_trip(&Request::Load { path: "/p.vproj".into() }, json!({"req":"load","path":"/p.vproj"}));
    round_trip(&Request::Zoom { pixels_per_second: 120.5 }, json!({"req":"zoom","pixels_per_second":120.5}));
    round_trip(
        &Request::Export { path: "/out/final.mp4".into(), overwrite: true },
        json!({"req":"export","path":"/out/final.mp4","overwrite":true}),
    );
    round_trip(&Request::CancelExport, json!({"req":"cancel_export"}));
}

#[test]
fn export_request_does_not_overwrite_by_default() {
    let r: Request = serde_json::from_str(r#"{"req":"export","path":"/out.mp4"}"#).unwrap();
    assert_eq!(r, Request::Export { path: "/out.mp4".into(), overwrite: false });
}

#[test]
fn session_state_reports_exports() {
    use ::timeline::protocol::{ExportJobStatus, ExportResult};
    // Absent when idle, and old clients' state dumps still parse.
    let idle = serde_json::to_value(SessionState::default()).unwrap();
    assert!(idle.get("export_job").is_none() && idle.get("last_export").is_none());
    let _: SessionState = serde_json::from_value(idle).unwrap();

    let running = SessionState { export_job: Some(ExportJobStatus { path: "/o.mp4".into(), progress: 0.25 }), ..Default::default() };
    let v = serde_json::to_value(&running).unwrap();
    assert_eq!(v["export_job"], json!({"path":"/o.mp4","progress":0.25}));
    assert_eq!(serde_json::from_value::<SessionState>(v).unwrap(), running);

    let failed = SessionState {
        last_export: Some(ExportResult { path: "/o.mp4".into(), ok: false, error: Some("cancelled".into()) }),
        ..Default::default()
    };
    let v = serde_json::to_value(&failed).unwrap();
    assert_eq!(v["last_export"], json!({"path":"/o.mp4","ok":false,"error":"cancelled"}));
    assert_eq!(serde_json::from_value::<SessionState>(v).unwrap(), failed);
    let done = ExportResult { path: "/o.mp4".into(), ok: true, error: None };
    assert_eq!(serde_json::to_value(&done).unwrap(), json!({"path":"/o.mp4","ok":true}));
}

#[test]
fn import_request_defaults() {
    let r: Request = serde_json::from_str(r#"{"req":"import","path":"/a.png"}"#).unwrap();
    assert_eq!(r, Request::Import { path: "/a.png".into(), track: None, start: None, place: true });
    let r: Request = serde_json::from_str(r#"{"req":"import","path":"/a.png","place":false}"#).unwrap();
    assert_eq!(r, Request::Import { path: "/a.png".into(), track: None, start: None, place: false });
}

#[test]
fn response_shapes() {
    round_trip(&Response::ok(), json!({"status":"ok"}));
    round_trip(
        &Response::outcome(Outcome::Clip { clip: ClipId(7) }),
        json!({"status":"ok","outcome":{"result":"clip","clip":7}}),
    );
    round_trip(
        &Response::outcome(Outcome::Split { left: ClipId(1), right: ClipId(2) }),
        json!({"status":"ok","outcome":{"result":"split","left":1,"right":2}}),
    );
    round_trip(
        &Response::outcome(Outcome::Gap { gap: Gap { track: TrackId(1), start: 0, end: 5 } }),
        json!({"status":"ok","outcome":{"result":"gap","gap":{"track":1,"start":0,"end":5}}}),
    );
    round_trip(&Response::outcome(Outcome::None), json!({"status":"ok","outcome":{"result":"none"}}));
    round_trip(&Response::outcome(Outcome::Count { count: 3 }), json!({"status":"ok","outcome":{"result":"count","count":3}}));
    round_trip(
        &Response::outcome(Outcome::Batch { outcomes: vec![Outcome::Track { track: TrackId(4) }, Outcome::Media { media: MediaId(5) }] }),
        json!({"status":"ok","outcome":{"result":"batch","outcomes":[{"result":"track","track":4},{"result":"media","media":5}]}}),
    );
    round_trip(&Response::error("boom"), json!({"status":"error","message":"boom"}));
    assert_eq!(
        serde_json::to_value(Response::error(EditError::ClipNotFound(ClipId(3)))).unwrap(),
        json!({"status":"error","message":"clip 3 not found"})
    );

    let mut f = fx(1);
    f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let state = Response::State { timeline: Box::new(f.tl.clone()), session: SessionState { playhead: 12, ..Default::default() } };
    let v = serde_json::to_value(&state).unwrap();
    assert_eq!(v["status"], "state");
    assert_eq!(v["timeline"]["frame_rate"], json!({"num":30,"den":1}));
    assert_eq!(v["timeline"]["tracks"][0]["clips"][0]["kind"], "video");
    assert_eq!(v["timeline"]["tracks"][0]["clips"][0]["linked_audio"], true);
    assert_eq!(v["session"]["playhead"], 12);
    let back: Response = serde_json::from_value(v).unwrap();
    assert_eq!(back, state);
}

fn sample_project() -> Timeline {
    let mut f = fx_rate(FrameRate::new(30000, 1001), 2);
    let v = f.tl.add_clip(f.tracks[0], f.av, 15, None).unwrap();
    f.tl.split_clip(v, 100).unwrap();
    f.tl.separate_audio(v).unwrap();
    f.tl.add_clip(f.tracks[1], f.png, 500, Some(33)).unwrap();
    f.tl.set_track_muted(f.tracks[1], true).unwrap();
    f.tl
}

#[test]
fn project_round_trip() {
    let tl = sample_project();
    let ed = Editor::new(tl.clone());
    let json = ed.to_json();
    let back = Editor::from_json(&json).unwrap();
    assert_eq!(*back.timeline(), tl);
    // Also via plain serde.
    let s = serde_json::to_string(&tl).unwrap();
    assert_eq!(serde_json::from_str::<Timeline>(&s).unwrap(), tl);
    // New ids after loading don't collide with existing ones.
    let mut ed = back;
    let Outcome::Track { track } = ed.apply(&Command::AddTrack { name: None, index: None }).unwrap() else { panic!() };
    let used: Vec<u64> = ed.timeline().tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id.0)).collect();
    assert!(!used.contains(&track.0));
}

fn project_value() -> Value {
    serde_json::to_value(sample_project()).unwrap()
}

#[test]
fn from_json_rejects_invalid_documents() {
    // Overlapping clips.
    let mut v = project_value();
    v["tracks"][0]["clips"][1]["start"] = json!(20);
    assert!(matches!(Editor::from_json(&v.to_string()), Err(EditError::Overlap(_))));
    // Unsorted clips.
    let mut v = project_value();
    let clips = v["tracks"][0]["clips"].as_array_mut().unwrap();
    clips.swap(0, 1);
    assert!(Editor::from_json(&v.to_string()).is_err());
    // Zero duration.
    let mut v = project_value();
    v["tracks"][0]["clips"][0]["duration"] = json!(0);
    assert_eq!(Editor::from_json(&v.to_string()).unwrap_err(), EditError::EmptyClip);
    // Negative start.
    let mut v = project_value();
    v["tracks"][0]["clips"][0]["start"] = json!(-1);
    assert_eq!(Editor::from_json(&v.to_string()).unwrap_err(), EditError::NegativeStart);
    // Past the end of the source.
    let mut v = project_value();
    v["tracks"][0]["clips"][1]["duration"] = json!(10_000);
    assert!(matches!(Editor::from_json(&v.to_string()), Err(EditError::OutOfSource { .. })));
    // Negative source_in.
    let mut v = project_value();
    v["tracks"][0]["clips"][0]["source_in"] = json!(-5);
    assert!(matches!(Editor::from_json(&v.to_string()), Err(EditError::OutOfSource { .. })));
    // Unknown media.
    let mut v = project_value();
    v["tracks"][0]["clips"][0]["media"] = json!(4242);
    assert_eq!(Editor::from_json(&v.to_string()).unwrap_err(), EditError::MediaNotFound(MediaId(4242)));
    // Not JSON / wrong shape.
    assert!(matches!(Editor::from_json("{"), Err(EditError::Invalid(_))));
    assert!(matches!(Editor::from_json("[]"), Err(EditError::Invalid(_))));
}

#[test]
fn from_json_rejects_duplicate_ids() {
    let mut v = project_value();
    let id = v["tracks"][0]["clips"][0]["id"].clone();
    v["tracks"][1]["clips"][0]["id"] = id;
    assert!(Editor::from_json(&v.to_string()).is_err(), "duplicate clip ids accepted");

    let mut v = project_value();
    let id = v["tracks"][0]["id"].clone();
    v["tracks"][1]["id"] = id;
    assert!(Editor::from_json(&v.to_string()).is_err(), "duplicate track ids accepted");

    let mut v = project_value();
    let id = v["media"][0]["id"].clone();
    v["media"][1]["id"] = id;
    assert!(Editor::from_json(&v.to_string()).is_err(), "duplicate media ids accepted");
}

#[test]
fn from_json_rejects_zero_frame_rate() {
    let mut v = project_value();
    v["frame_rate"] = json!({"num": 0, "den": 1});
    assert!(Editor::from_json(&v.to_string()).is_err());
    let mut v = project_value();
    v["frame_rate"] = json!({"num": 30, "den": 0});
    assert!(Editor::from_json(&v.to_string()).is_err());
}

/// A hand-written project (e.g. by an agent) need not carry the internal id
/// counter, and a stale counter must never cause id reuse.
#[test]
fn hand_written_project_without_id_counter() {
    let doc = json!({
        "frame_rate": {"num": 25, "den": 1},
        "width": 1280, "height": 720,
        "media": [{"id": 1, "name": "a.mp4", "info": video_av(4.0)}],
        "tracks": [{"id": 2, "name": "V1", "clips": [
            {"id": 3, "media": 1, "kind": "video", "name": "a.mp4", "start": 0, "duration": 100, "source_in": 0}
        ]}]
    });
    let mut ed = Editor::from_json(&doc.to_string()).expect("hand-written project should load");
    let clip = &ed.timeline().tracks[0].clips[0];
    assert!(!clip.linked_audio && !ed.timeline().tracks[0].muted);
    let Outcome::Track { track } = ed.apply(&Command::AddTrack { name: None, index: None }).unwrap() else { panic!() };
    assert!(track.0 > 3, "new id {track} collides with existing ids");
}

#[test]
fn stale_id_counter_is_repaired_on_load() {
    let mut v = project_value();
    v["next_id"] = json!(1);
    let mut ed = Editor::from_json(&v.to_string()).unwrap();
    ed.apply(&Command::AddTrack { name: None, index: None }).unwrap();
    let Outcome::Clip { clip } = ed
        .apply(&Command::AddClip { track: ed.timeline().tracks[2].id, media: MediaId(4), start: 0, source_in: 0, duration: Some(3) })
        .unwrap()
    else {
        panic!()
    };
    ed.timeline().validate().unwrap();
    assert_eq!(ed.timeline().locate(clip).unwrap().0, 2);
    // Every id in the document is unique.
    let tl = ed.timeline();
    let mut all: Vec<u64> = tl.media.iter().map(|m| m.id.0).collect();
    all.extend(tl.tracks.iter().map(|t| t.id.0));
    all.extend(tl.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id.0)));
    let n = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), n, "ids reused after loading a stale counter");
}

#[test]
fn replace_repairs_id_counter() {
    let mut v = project_value();
    v["next_id"] = json!(1);
    let tl: Timeline = serde_json::from_value(v).unwrap();
    let mut ed = Editor::default();
    ed.replace(tl).unwrap();
    let Outcome::Track { track } = ed.apply(&Command::AddTrack { name: None, index: None }).unwrap() else { panic!() };
    assert_eq!(ed.timeline().tracks.iter().filter(|t| t.id == track).count(), 1);
    assert!(ed.timeline().media.iter().all(|m| m.id.0 != track.0));
}

#[test]
fn copy_paste_command_shapes() {
    round_trip(
        &Command::DuplicateClip { clip: ClipId(3), track: TrackId(2), start: 40 },
        json!({"op":"duplicate_clip","clip":3,"track":2,"start":40}),
    );
    let tpl = ClipTemplate {
        media: MediaId(1),
        kind: ClipKind::Video,
        name: "a.mp4".into(),
        offset: 0,
        track_offset: 1,
        duration: 30,
        source_in: 12,
        linked_audio: true,
        color: None,
    };
    round_trip(
        &Command::PasteClips { track: TrackId(2), start: 90, clips: vec![tpl] },
        json!({"op":"paste_clips","track":2,"start":90,"clips":[{"media":1,"kind":"video","name":"a.mp4",
            "offset":0,"track_offset":1,"duration":30,"source_in":12,"linked_audio":true}]}),
    );
    let c: ClipTemplate =
        serde_json::from_value(json!({"media":4,"kind":"image","name":"p.png","duration":10})).unwrap();
    assert_eq!((c.offset, c.track_offset, c.source_in, c.linked_audio), (0, 0, 0, false));
    round_trip(&Outcome::Clips { clips: vec![ClipId(7), ClipId(8)] }, json!({"result":"clips","clips":[7,8]}));
}

#[test]
fn color_command_shapes() {
    let grade = ColorCorrection { exposure: 0.5, saturation: -1.0, ..Default::default() };
    round_trip(
        &Command::SetClipColor { clip: ClipId(5), color: Some(grade.clone()) },
        json!({"op":"set_clip_color","clip":5,"color":{"exposure":0.5,"saturation":-1.0}}),
    );
    round_trip(&Command::SetMediaColor { media: MediaId(1), color: None }, json!({"op":"set_media_color","media":1,"color":null}));
    round_trip(
        &Command::AddAdjustmentLayer { track: None, index: Some(0), start: 90, duration: Some(60), color: Some(grade) },
        json!({"op":"add_adjustment_layer","track":null,"index":0,"start":90,"duration":60,
            "color":{"exposure":0.5,"saturation":-1.0}}),
    );
    let c: ColorCorrection = serde_json::from_value(json!({"curves":{"red":[{"x":0,"y":0.1},{"x":1,"y":1}]}})).unwrap();
    assert_eq!(c.curves.red.0, vec![CurvePoint::new(0.0, 0.1), CurvePoint::new(1.0, 1.0)]);
    assert!(c.curves.master.is_identity());
    let c: ColorCorrection =
        serde_json::from_value(json!({"colors":[{"target":"greens","lightness":0.2},{"target":{"hue":200,"width":30},"saturation":1}]}))
            .unwrap();
    assert_eq!(c.colors.len(), 2);
    assert_eq!(c.colors[0].target, ColorTarget::Preset(ColorPreset::Greens));
    assert_eq!(c.colors[1].target, ColorTarget::Custom { hue: 200.0, width: 30.0 });
    assert!(serde_json::from_value::<ColorCorrection>(json!({"colors":[{"target":"purples"}]})).is_err());
}

#[test]
fn use_proxies_command_shape() {
    round_trip(&Command::SetUseProxies { enabled: false }, json!({"op":"set_use_proxies","enabled":false}));
}
