//! Project settings: canvas size, frame rate re-timing, encoding.

mod common;
use common::*;
use ::timeline::*;

fn tl_at(rate: FrameRate) -> Timeline {
    Timeline::new(rate, 1920, 1080)
}

fn apply(tl: &mut Timeline, change: SettingsChange) -> EditResult<()> {
    Command::SetProjectSettings { change }.apply_to(tl).map(|_| ())
}

#[test]
fn defaults_are_h264_high_aac() {
    let tl = Timeline::default();
    assert!(tl.encoding.is_default());
    assert_eq!(tl.encoding.video_codec, VideoCodec::H264);
    assert_eq!(tl.encoding.quality.crf(), 18);
    assert_eq!(tl.encoding.audio_bitrate_kbps, 192);
    let args = tl.encoding.ffmpeg_args().join(" ");
    assert!(args.contains("libx264") && args.contains("-crf 18") && args.contains("-b:a 192k"), "{args}");
}

#[test]
fn old_project_json_without_encoding_loads_with_default() {
    let mut v = serde_json::to_value(Timeline::default()).unwrap();
    v.as_object_mut().unwrap().remove("encoding");
    let ed = Editor::from_json(&v.to_string()).unwrap();
    assert!(ed.timeline().encoding.is_default());
}

#[test]
fn size_change_and_validation() {
    let mut tl = tl_at(FrameRate::fps(30));
    apply(&mut tl, SettingsChange { width: Some(1080), height: Some(1920), ..Default::default() }).unwrap();
    assert_eq!((tl.width, tl.height), (1080, 1920));
    let before = tl.clone();
    for (w, h) in [(0, 1080), (1921, 1080), (1920, 9000), (8, 8)] {
        assert!(apply(&mut tl, SettingsChange { width: Some(w), height: Some(h), ..Default::default() }).is_err());
        assert_eq!(tl, before, "failed change must be a no-op");
    }
    // One invalid field rejects the whole change.
    assert!(apply(&mut tl, SettingsChange { width: Some(1280), height: Some(7), ..Default::default() }).is_err());
    assert_eq!(tl, before);
}

#[test]
fn bad_frame_rate_rejected() {
    let mut tl = tl_at(FrameRate::fps(30));
    let before = tl.clone();
    for r in [FrameRate::new(1, 2), FrameRate::new(1000, 1)] {
        assert!(apply(&mut tl, SettingsChange { frame_rate: Some(r), ..Default::default() }).is_err());
    }
    assert_eq!(tl, before);
}

#[test]
fn retime_preserves_seconds_30_to_25() {
    let mut tl = tl_at(FrameRate::fps(30));
    let t = tl.add_track(None, None);
    let v = tl.add_media(video_av(10.0));
    let a = tl.add_clip_from(t, v, 30, 60, Some(90)).unwrap(); // 1s..4s, src 2s
    let b = tl.add_clip(t, v, 150, Some(60)).unwrap(); // 5s..7s
    apply(&mut tl, SettingsChange { frame_rate: Some(FrameRate::fps(25)), ..Default::default() }).unwrap();
    assert_eq!(tl.frame_rate, FrameRate::fps(25));
    let a = tl.clip(a).unwrap().clone();
    let b = tl.clip(b).unwrap().clone();
    assert_eq!((a.start, a.duration, a.source_in), (25, 75, 50));
    assert_eq!((b.start, b.duration), (125, 50));
    assert!(a.linked_audio);
    tl.validate().unwrap();
}

#[test]
fn retime_is_undoable_through_editor() {
    let mut tl = tl_at(FrameRate::fps(24));
    let t = tl.add_track(None, None);
    let v = tl.add_media(video_av(4.0));
    tl.add_clip(t, v, 12, None).unwrap();
    let mut ed = Editor::new(tl);
    let before = ed.timeline().clone();
    ed.apply(&Command::SetProjectSettings {
        change: SettingsChange { frame_rate: Some(FrameRate::new(30000, 1001)), ..Default::default() },
    })
    .unwrap();
    assert_ne!(ed.timeline(), &before);
    assert!(ed.undo());
    assert_eq!(ed.timeline(), &before);
}

#[test]
fn retime_never_overlaps_or_exceeds_source() {
    // Many 1-frame clips at 60 fps squeezed onto a 24 fps grid: rounding
    // would collapse them, the fix-up must keep them ordered and disjoint.
    let mut tl = tl_at(FrameRate::fps(60));
    let t = tl.add_track(None, None);
    let v = tl.add_media(video_only(2.0));
    let ids: Vec<_> = (0..40).map(|i| tl.add_clip_from(t, v, i, i, Some(1)).unwrap()).collect();
    let img = tl.add_media(png_alpha());
    let t2 = tl.add_track(None, None);
    tl.add_clip(t2, img, 7, Some(3)).unwrap();
    // A clip that ends exactly at the source end.
    let t3 = tl.add_track(None, None);
    let full = tl.add_clip(t3, v, 0, None).unwrap();
    apply(&mut tl, SettingsChange { frame_rate: Some(FrameRate::fps(24)), ..Default::default() }).unwrap();
    tl.validate().unwrap();
    let order: Vec<_> = tl.tracks[0].clips.iter().map(|c| c.id).collect();
    assert_eq!(order, ids, "order preserved");
    assert_eq!(tl.clip(full).unwrap().duration, 48);
    // Round trip through several rates keeps invariants.
    for r in FRAME_RATE_PRESETS {
        apply(&mut tl, SettingsChange { frame_rate: Some(r), ..Default::default() }).unwrap();
        tl.validate().unwrap();
    }
}

#[test]
fn settings_command_json_shape() {
    let cmd: Command = serde_json::from_str(
        r#"{"op":"set_project_settings","width":1280,"height":720,"frame_rate":{"num":25,"den":1}}"#,
    )
    .unwrap();
    match &cmd {
        Command::SetProjectSettings { change } => {
            assert_eq!(change.width, Some(1280));
            assert_eq!(change.frame_rate, Some(FrameRate::fps(25)));
            assert_eq!(change.encoding, None);
        }
        other => panic!("{other:?}"),
    }
    let back: Command = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
    assert_eq!(back, cmd);
    let enc: Command = serde_json::from_str(
        r#"{"op":"set_project_settings","encoding":{"video_codec":"pro_res","quality":"low","audio_bitrate_kbps":320}}"#,
    )
    .unwrap();
    let mut tl = Timeline::default();
    enc.apply_to(&mut tl).unwrap();
    assert_eq!(tl.encoding.video_codec, VideoCodec::ProRes);
    assert!(tl.encoding.ffmpeg_args().join(" ").contains("prores_ks"));
}
