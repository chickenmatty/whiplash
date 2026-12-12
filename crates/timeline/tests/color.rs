//! Colour correction: the maths, clip / media / adjustment-layer grades,
//! which corrections reach a picture, and the JSON shapes.

mod common;
use ::timeline::color::{Grade, Param, cube_lut, eval_chain};
use ::timeline::*;
use common::*;
use serde_json::json;

fn cc(f: impl FnOnce(&mut ColorCorrection)) -> ColorCorrection {
    let mut c = ColorCorrection::default();
    f(&mut c);
    c
}

fn close(a: [f32; 3], b: [f32; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
}

// ----------------------------------------------------------------------
// Maths
// ----------------------------------------------------------------------

#[test]
fn default_is_identity() {
    let id = ColorCorrection::default();
    assert!(id.is_identity());
    let g = Grade::new(&id);
    for v in [0u8, 1, 17, 128, 200, 255] {
        assert_eq!(g.eval_u8(v, 255 - v, v / 2), [v, 255 - v, v / 2]);
    }
    assert!(close(id.eval([0.3, 0.6, 0.9]), [0.3, 0.6, 0.9]));
    // An explicit straight curve is the identity too.
    let straight = cc(|c| c.curves.master = Curve(vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(1.0, 1.0)]));
    assert!(straight.is_identity());
}

#[test]
fn exposure_doubles_linear_light() {
    let c = cc(|c| c.exposure = 1.0);
    let v = 0.4f32;
    let expect = color::linear_to_srgb(color::srgb_to_linear(v) * 2.0);
    assert!((c.tone(0, v) - expect).abs() < 1e-5);
    assert!(c.tone(0, v) > v);
    assert_eq!(c.tone(0, 0.0), 0.0);
}

#[test]
fn contrast_pivots_on_mid_grey() {
    let up = cc(|c| c.contrast = 0.5);
    assert!((up.tone(0, 0.5) - 0.5).abs() < 1e-6);
    assert!(up.tone(0, 0.7) > 0.7 && up.tone(0, 0.3) < 0.3);
    let down = cc(|c| c.contrast = -1.0);
    assert!((down.tone(0, 1.0) - 0.625).abs() < 1e-6, "¼ slope around 0.5");
}

#[test]
fn highlights_and_shadows_leave_black_and_white() {
    let c = cc(|c| {
        c.highlights = -1.0;
        c.shadows = 1.0;
    });
    assert_eq!(c.tone(0, 0.0), 0.0);
    assert_eq!(c.tone(0, 1.0), 1.0);
    assert!(c.tone(0, 0.3) > 0.3, "shadows lifted");
    assert!(c.tone(0, 0.75) < 0.75, "highlights pulled down");
}

#[test]
fn curves_pass_through_points_without_overshoot() {
    let curve = Curve(vec![
        CurvePoint::new(0.0, 0.1),
        CurvePoint::new(0.25, 0.2),
        CurvePoint::new(0.5, 0.8),
        CurvePoint::new(1.0, 0.9),
    ]);
    for p in &curve.0 {
        assert!((curve.eval(p.x) - p.y).abs() < 1e-6);
    }
    let mut last = 0.0;
    for i in 0..=1000 {
        let v = curve.eval(i as f32 / 1000.0);
        assert!(v >= last - 1e-6, "monotone points give a monotone curve");
        assert!((0.1..=0.9).contains(&v), "never overshoots: {v}");
        last = v;
    }
    // Flat outside the end points.
    let inner = Curve(vec![CurvePoint::new(0.2, 0.3), CurvePoint::new(0.8, 0.6)]);
    assert_eq!(inner.eval(0.0), 0.3);
    assert_eq!(inner.eval(1.0), 0.6);
}

#[test]
fn channel_curves_only_touch_their_channel() {
    let c = cc(|c| c.curves.red = Curve(vec![CurvePoint::new(0.0, 0.2), CurvePoint::new(1.0, 1.0)]));
    let out = c.eval([0.0, 0.0, 0.0]);
    assert!((out[0] - 0.2).abs() < 1e-6 && out[1] == 0.0 && out[2] == 0.0);
}

#[test]
fn saturation_and_hue_keep_greys_grey() {
    for c in [cc(|c| c.saturation = -1.0), cc(|c| c.saturation = 1.0), cc(|c| c.hue = 120.0)] {
        let out = c.eval([0.4, 0.4, 0.4]);
        assert!(close(out, [0.4, 0.4, 0.4]), "{c:?} → {out:?}");
    }
    let grey = cc(|c| c.saturation = -1.0).eval([1.0, 0.0, 0.0]);
    assert!((grey[0] - grey[1]).abs() < 1e-5 && (grey[1] - grey[2]).abs() < 1e-5);
    assert!((grey[0] - 0.2126).abs() < 1e-4, "red's Rec. 709 luma");
    // A third of a turn moves red towards green.
    let turned = cc(|c| c.hue = 120.0).eval([0.8, 0.2, 0.2]);
    assert!(turned[1] > turned[0] && turned[1] > turned[2], "{turned:?}");
}

#[test]
fn lightness_mixes_towards_white_or_black() {
    assert!(close(cc(|c| c.lightness = 0.5).eval([0.0, 0.5, 1.0]), [0.5, 0.75, 1.0]));
    assert!(close(cc(|c| c.lightness = -0.5).eval([0.0, 0.5, 1.0]), [0.0, 0.25, 0.5]));
}

#[test]
fn tabulated_grade_matches_exact_maths_at_8_bit_levels() {
    let c = cc(|c| {
        c.exposure = 0.7;
        c.contrast = 0.3;
        c.shadows = 0.4;
        c.hue = 25.0;
        c.saturation = 0.3;
        c.lightness = -0.1;
        c.curves.master = Curve(vec![CurvePoint::new(0.0, 0.05), CurvePoint::new(0.6, 0.7), CurvePoint::new(1.0, 1.0)]);
    });
    let g = Grade::new(&c);
    for (r, gr, b) in [(0u8, 0u8, 0u8), (10, 128, 240), (255, 255, 255), (90, 30, 200)] {
        let exact = g.eval([r as f32 / 255.0, gr as f32 / 255.0, b as f32 / 255.0]).map(color::to_u8);
        assert_eq!(g.eval_u8(r, gr, b), exact);
    }
}

#[test]
fn cube_lut_has_the_ffmpeg_layout() {
    let chain = [Grade::new(&cc(|c| c.lightness = 0.5))];
    let text = cube_lut(&chain, 3);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "LUT_3D_SIZE 3");
    assert_eq!(lines.len(), 3 + 27);
    // Red varies fastest: entry 1 is (0.5, 0, 0) → lightness 0.5.
    assert_eq!(lines[3], "0.500000 0.500000 0.500000");
    assert_eq!(lines[4], "0.750000 0.500000 0.500000");
    assert_eq!(lines.last().unwrap(), &"1.000000 1.000000 1.000000");
    // Chains apply in order.
    let two = [Grade::new(&cc(|c| c.lightness = -0.5)), Grade::new(&cc(|c| c.lightness = 0.5))];
    assert!(close(eval_chain(&two, [1.0, 0.0, 0.0]), [0.75, 0.5, 0.5]));
}

#[test]
fn set_clamps_and_validate_rejects_bad_values() {
    let mut c = ColorCorrection::default();
    c.set(Param::Exposure, 9.0);
    assert_eq!(c.exposure, 4.0);
    c.set(Param::Hue, f32::NAN);
    assert_eq!(c.hue, 0.0);
    assert!(c.validate().is_ok());
    assert!(cc(|c| c.saturation = 1.5).validate().is_err());
    assert!(cc(|c| c.curves.master = Curve(vec![CurvePoint::new(0.0, 0.0)])).validate().is_err());
    let backwards = Curve(vec![CurvePoint::new(0.5, 0.0), CurvePoint::new(0.5, 1.0)]);
    assert!(cc(|c| c.curves.blue = backwards).validate().is_err());
    let outside = Curve(vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(1.0, 1.2)]);
    assert!(cc(|c| c.curves.green = outside).validate().is_err());
}

// ----------------------------------------------------------------------
// Editing
// ----------------------------------------------------------------------

#[test]
fn clip_color_is_set_replaced_and_removed() {
    let mut f = fx(1);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let warm = cc(|c| c.hue = 10.0);
    f.tl.set_clip_color(v, Some(warm.clone())).unwrap();
    assert_eq!(f.tl.clip(v).unwrap().color, Some(warm));
    // An identity correction is stored as none.
    f.tl.set_clip_color(v, Some(ColorCorrection::default())).unwrap();
    assert_eq!(f.tl.clip(v).unwrap().color, None);
    f.tl.validate().unwrap();
}

#[test]
fn clip_color_failures_leave_the_document_unchanged() {
    let mut f = fx(2);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let a = f.tl.add_clip(f.tracks[1], f.wav, 0, None).unwrap();
    let ok = cc(|c| c.exposure = 1.0);
    assert_rejected(&mut f.tl, EditError::ClipNotFound(ClipId(999)), |tl| tl.set_clip_color(ClipId(999), Some(ok.clone())));
    assert_rejected(&mut f.tl, EditError::Invalid(format!("clip {a} has no picture to colour correct")), |tl| {
        tl.set_clip_color(a, Some(ok.clone()))
    });
    let bad = cc(|c| c.exposure = 5.0);
    let before = f.tl.clone();
    assert!(matches!(f.tl.set_clip_color(v, Some(bad)), Err(EditError::Invalid(_))));
    assert_eq!(f.tl, before);
}

#[test]
fn media_color_applies_to_every_clip_of_it() {
    let mut f = fx(2);
    let a = f.tl.add_clip(f.tracks[0], f.av, 0, Some(30)).unwrap();
    let b = f.tl.add_clip(f.tracks[1], f.av, 100, Some(30)).unwrap();
    let other = f.tl.add_clip(f.tracks[1], f.silent, 0, Some(30)).unwrap();
    let source = cc(|c| c.saturation = -0.5);
    f.tl.set_media_color(f.av, Some(source.clone())).unwrap();
    let grades = |tl: &Timeline, clip: ClipId, frame: Frame| {
        let (ti, _) = tl.locate(clip).unwrap();
        tl.grades_at(ti, tl.clip(clip).unwrap(), frame).into_iter().cloned().collect::<Vec<_>>()
    };
    assert_eq!(grades(&f.tl, a, 0), vec![source.clone()]);
    assert_eq!(grades(&f.tl, b, 100), vec![source.clone()]);
    assert!(grades(&f.tl, other, 0).is_empty());
    // The clip's own correction comes after the source's.
    let own = cc(|c| c.exposure = 0.5);
    f.tl.set_clip_color(b, Some(own.clone())).unwrap();
    assert_eq!(grades(&f.tl, b, 100), vec![source, own]);
    // Audio media can't be graded; nothing changes.
    assert_rejected(&mut f.tl, EditError::Invalid(format!("media {} has no picture to colour correct", f.wav)), |tl| {
        tl.set_media_color(f.wav, Some(cc(|c| c.hue = 1.0)))
    });
    f.tl.validate().unwrap();
}

#[test]
fn adjustment_layer_goes_on_a_new_top_track_by_default() {
    let mut f = fx(1);
    f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let adj = f.tl.add_adjustment_layer(None, None, 30, None, None).unwrap();
    let (ti, _) = f.tl.locate(adj).unwrap();
    assert_eq!(ti, 0);
    assert_eq!(f.tl.tracks.len(), 2);
    assert_eq!(f.tl.tracks[0].name, "Adjustment 1");
    let c = f.tl.clip(adj).unwrap();
    assert_eq!((c.kind, c.start, c.duration, c.source_in), (ClipKind::Adjustment, 30, 150, 0));
    assert!(!c.has_picture() && !c.has_audio() && c.can_grade());
    // The media item is created once and reused.
    let m = f.tl.adjustment_media().unwrap();
    assert_eq!(c.media, m);
    let second = f.tl.add_adjustment_layer(Some(f.tl.tracks[0].id), None, 200, Some(10), None).unwrap();
    assert_eq!(f.tl.clip(second).unwrap().media, m);
    assert_eq!(f.tl.media.iter().filter(|m| m.info.kind == MediaKind::Adjustment).count(), 1);
    assert_eq!(f.tl.tracks.len(), 2);
    // Trims freely (no source length), splits keep source_in at 0.
    f.tl.trim_end(second, 2000).unwrap();
    let (_, r) = f.tl.split_clip(second, 500).unwrap();
    assert_eq!(f.tl.clip(r).unwrap().source_in, 0);
    f.tl.validate().unwrap();
}

#[test]
fn adjustment_layer_failures_leave_the_document_unchanged() {
    let mut f = fx(1);
    let t = f.tracks[0];
    f.tl.add_clip(t, f.av, 0, Some(60)).unwrap();
    let v = f.tl.tracks[0].clips[0].id;
    assert_rejected(&mut f.tl, EditError::Overlap(v), |tl| tl.add_adjustment_layer(Some(t), None, 10, None, None));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(999)), |tl| {
        tl.add_adjustment_layer(Some(TrackId(999)), None, 10, None, None)
    });
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.add_adjustment_layer(None, None, -1, None, None));
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.add_adjustment_layer(None, None, 0, Some(0), None));
    assert!(f.tl.adjustment_media().is_none(), "no media item left behind");
}

#[test]
fn adjustment_layers_grade_tracks_below_while_they_cover_them() {
    let mut f = fx(3);
    // Track 2 (bottom): a long video. Track 1: an image. Adjustments above.
    let v = f.tl.add_clip(f.tracks[2], f.av, 0, Some(300)).unwrap();
    let img = f.tl.add_clip(f.tracks[1], f.png, 0, Some(300)).unwrap();
    let low = cc(|c| c.contrast = 0.2);
    let high = cc(|c| c.saturation = -1.0);
    // Between the image and the video, frames 50..150.
    let mid = f.tl.add_adjustment_layer(None, Some(2), 50, Some(100), Some(low.clone())).unwrap();
    // On top of everything, frames 100..200.
    let top = f.tl.add_adjustment_layer(None, Some(0), 100, Some(100), Some(high.clone())).unwrap();
    f.tl.validate().unwrap();
    let at = |tl: &Timeline, clip: ClipId, frame: Frame| {
        let (ti, _) = tl.locate(clip).unwrap();
        tl.grades_at(ti, tl.clip(clip).unwrap(), frame).into_iter().cloned().collect::<Vec<_>>()
    };
    assert!(at(&f.tl, v, 10).is_empty());
    assert_eq!(at(&f.tl, v, 60), vec![low.clone()]);
    // Nearest layer first.
    assert_eq!(at(&f.tl, v, 120), vec![low.clone(), high.clone()]);
    assert_eq!(at(&f.tl, v, 199), vec![high.clone()]);
    assert!(at(&f.tl, v, 200).is_empty());
    // The image is above `mid`, so only `top` reaches it.
    assert_eq!(at(&f.tl, img, 120), vec![high.clone()]);
    // Runs tile the clip.
    let (ti, _) = f.tl.locate(v).unwrap();
    let runs: Vec<(Frame, Frame, usize)> =
        f.tl.grade_runs(ti, f.tl.clip(v).unwrap(), 0, 300).into_iter().map(|(a, b, g)| (a, b, g.len())).collect();
    assert_eq!(runs, vec![(0, 50, 0), (50, 100, 1), (100, 150, 2), (150, 200, 1), (200, 300, 0)]);
    // A hidden adjustment track does nothing.
    let top_track = f.tl.clip_track(top).unwrap();
    f.tl.set_track_hidden(top_track, true).unwrap();
    assert_eq!(at(&f.tl, v, 120), vec![low.clone()]);
    // An adjustment with no correction does nothing either.
    f.tl.set_clip_color(mid, None).unwrap();
    assert!(at(&f.tl, v, 120).is_empty());
}

#[test]
fn copy_paste_split_and_duplicate_keep_the_grade() {
    let mut f = fx(2);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, Some(60)).unwrap();
    let g = cc(|c| c.hue = -30.0);
    f.tl.set_clip_color(v, Some(g.clone())).unwrap();
    let (_, right) = f.tl.split_clip(v, 30).unwrap();
    assert_eq!(f.tl.clip(right).unwrap().color, Some(g.clone()));
    let d = f.tl.duplicate_clip(v, f.tracks[1], 100).unwrap();
    assert_eq!(f.tl.clip(d).unwrap().color, Some(g.clone()));
    let adj = f.tl.add_adjustment_layer(None, None, 0, Some(20), Some(g.clone())).unwrap();
    let tpl = ClipTemplate::from_clips([(0, f.tl.clip(adj).unwrap())]);
    assert_eq!(tpl[0].color, Some(g.clone()));
    let pasted = f.tl.paste_clips(f.tl.tracks[0].id, 500, &tpl).unwrap();
    let p = f.tl.clip(pasted[0]).unwrap();
    assert_eq!((p.kind, p.color.clone()), (ClipKind::Adjustment, Some(g)));
    f.tl.validate().unwrap();
}

#[test]
fn templates_must_match_their_media() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let tpl = ClipTemplate {
        media: f.av,
        kind: ClipKind::Adjustment,
        name: "x".into(),
        offset: 0,
        track_offset: 0,
        duration: 10,
        source_in: 0,
        linked_audio: false,
        color: None,
    };
    let before = f.tl.clone();
    assert!(f.tl.paste_clips(t, 0, &[tpl]).is_err());
    assert_eq!(f.tl, before);
}

#[test]
fn commands_go_through_the_editor_with_undo() {
    let mut f = fx(1);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let mut ed = Editor::new(f.tl.clone());
    let g = cc(|c| c.exposure = -1.0);
    ed.apply(&Command::SetClipColor { clip: v, color: Some(g.clone()) }).unwrap();
    ed.apply(&Command::SetMediaColor { media: f.av, color: Some(g.clone()) }).unwrap();
    let Outcome::Clip { clip } =
        ed.apply(&Command::AddAdjustmentLayer { track: None, index: None, start: 0, duration: Some(30), color: None }).unwrap()
    else {
        panic!()
    };
    assert_eq!(ed.timeline().clip(clip).unwrap().kind, ClipKind::Adjustment);
    ed.timeline().validate().unwrap();
    assert!(ed.undo());
    assert!(ed.timeline().adjustment_media().is_none(), "one undo step removes track, media and clip");
    assert!(ed.undo());
    assert!(ed.undo());
    assert_eq!(ed.timeline().clip(v).unwrap().color, None);
}

#[test]
fn loading_rejects_invalid_grades() {
    let mut f = fx(1);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    f.tl.set_clip_color(v, Some(cc(|c| c.exposure = 1.0))).unwrap();
    let mut json: serde_json::Value = serde_json::to_value(&f.tl).unwrap();
    json["tracks"][0]["clips"][0]["color"]["exposure"] = json!(12.0);
    assert!(Editor::from_json(&json.to_string()).is_err());
}

// ----------------------------------------------------------------------
// JSON
// ----------------------------------------------------------------------

#[test]
fn json_shapes() {
    let g = cc(|c| {
        c.exposure = 0.5;
        c.saturation = -0.25;
        c.curves.master = Curve(vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.75), CurvePoint::new(1.0, 1.0)]);
    });
    let cmd = Command::SetClipColor { clip: ClipId(3), color: Some(g.clone()) };
    let expected = json!({"op":"set_clip_color","clip":3,"color":{"exposure":0.5,"saturation":-0.25,
        "curves":{"master":[{"x":0.0,"y":0.0},{"x":0.5,"y":0.75},{"x":1.0,"y":1.0}]}}});
    assert_eq!(serde_json::to_value(&cmd).unwrap(), expected);
    assert_eq!(serde_json::from_value::<Command>(expected).unwrap(), cmd);
    // Every field is optional.
    let c: Command = serde_json::from_value(json!({"op":"set_media_color","media":1,"color":{"hue":45}})).unwrap();
    assert_eq!(c, Command::SetMediaColor { media: MediaId(1), color: Some(cc(|c| c.hue = 45.0)) });
    let c: Command = serde_json::from_value(json!({"op":"set_clip_color","clip":2})).unwrap();
    assert_eq!(c, Command::SetClipColor { clip: ClipId(2), color: None });
    let c: Command = serde_json::from_value(json!({"op":"add_adjustment_layer","start":30})).unwrap();
    assert_eq!(c, Command::AddAdjustmentLayer { track: None, index: None, start: 30, duration: None, color: None });
    // Old projects (no colour fields) still load, and ungraded clips don't grow a field.
    let mut f = fx(1);
    f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let v = serde_json::to_value(&f.tl).unwrap();
    assert!(v["tracks"][0]["clips"][0].get("color").is_none());
    assert!(v["media"][0].get("color").is_none());
    assert_eq!(serde_json::to_value(MediaKind::Adjustment).unwrap(), json!("adjustment"));
    assert_eq!(serde_json::to_value(ClipKind::Adjustment).unwrap(), json!("adjustment"));
}

// ----------------------------------------------------------------------
// Colour ranges
// ----------------------------------------------------------------------

fn range(target: ColorTarget, f: impl FnOnce(&mut ColorRange)) -> ColorRange {
    let mut r = ColorRange::new(target);
    f(&mut r);
    r
}

#[test]
fn hsl_round_trips() {
    for rgb in [[1.0, 0.0, 0.0], [0.2, 0.6, 0.9], [0.5, 0.5, 0.5], [0.9, 0.8, 0.1], [0.0, 0.0, 0.0]] {
        let back = color::hsl_to_rgb(color::rgb_to_hsl(rgb));
        assert!(close(back, rgb), "{rgb:?} → {back:?}");
    }
    assert_eq!(color::rgb_to_hsl([0.0, 1.0, 0.0])[0], 120.0);
    assert_eq!(color::hue_of([0.5, 0.5, 0.5]), None);
    assert_eq!(color::hue_of([0.0, 0.0, 1.0]), Some(240.0));
}

#[test]
fn hex_parsing() {
    assert_eq!(color::parse_hex("#ff0000"), Some([1.0, 0.0, 0.0]));
    assert_eq!(color::parse_hex("00f"), Some([0.0, 0.0, 1.0]));
    assert_eq!(color::parse_hex(" #FFFFFF "), Some([1.0, 1.0, 1.0]));
    assert_eq!(color::parse_hex("#12345"), None);
    assert_eq!(color::parse_hex("zzzzzz"), None);
    assert_eq!(color::to_hex([1.0, 0.5, 0.0]), "#ff8000");
}

#[test]
fn preset_weights_cover_the_wheel() {
    for h in (0..360).step_by(7) {
        let sum: f32 = ColorPreset::ALL.iter().map(|p| ColorTarget::Preset(*p).weight(h as f32)).sum();
        assert!((sum - 1.0).abs() < 1e-4, "hue {h}: {sum}");
    }
    let reds = ColorTarget::Preset(ColorPreset::Reds);
    assert_eq!(reds.weight(0.0), 1.0);
    assert!((reds.weight(350.0) - reds.weight(10.0)).abs() < 1e-6, "wraps around 360");
    assert_eq!(reds.weight(60.0), 0.0);
    let custom = ColorTarget::Custom { hue: 30.0, width: 20.0 };
    assert_eq!(custom.weight(30.0), 1.0);
    assert_eq!(custom.weight(41.0), 0.0);
}

#[test]
fn a_range_only_changes_its_colours_and_leaves_greys() {
    let c = cc(|c| c.colors = vec![range(ColorTarget::Preset(ColorPreset::Blues), |r| r.saturation = -1.0)]);
    // Pure blue loses its colour.
    let blue = c.eval([0.0, 0.0, 1.0]);
    assert!((blue[0] - blue[2]).abs() < 1e-4 && (blue[1] - blue[2]).abs() < 1e-4, "{blue:?}");
    // Red and grey are untouched.
    assert!(close(c.eval([1.0, 0.0, 0.0]), [1.0, 0.0, 0.0]));
    assert!(close(c.eval([0.4, 0.4, 0.4]), [0.4, 0.4, 0.4]));
    // Hue shift: greens turned towards blue.
    let g = cc(|c| c.colors = vec![range(ColorTarget::Preset(ColorPreset::Greens), |r| r.hue = 60.0)]).eval([0.0, 1.0, 0.0]);
    assert!(close(g, [0.0, 1.0, 1.0]), "{g:?}");
    // Lightness: reds to white.
    let w = cc(|c| c.colors = vec![range(ColorTarget::Preset(ColorPreset::Reds), |r| r.lightness = 1.0)]).eval([1.0, 0.0, 0.0]);
    assert!(close(w, [1.0, 1.0, 1.0]), "{w:?}");
}

#[test]
fn custom_range_from_a_hex_colour() {
    let orange = color::parse_hex("#ff8000").unwrap();
    let hue = color::hue_of(orange).unwrap();
    let c = cc(|c| c.colors = vec![range(ColorTarget::Custom { hue, width: 30.0 }, |r| r.saturation = -1.0)]);
    let out = c.eval(orange);
    assert!((out[0] - out[1]).abs() < 1e-3, "orange greyed: {out:?}");
    assert!(close(c.eval([0.0, 0.0, 1.0]), [0.0, 0.0, 1.0]), "blue untouched");
    // The tabulated 8-bit path agrees with the exact one.
    let g = Grade::new(&c);
    assert_eq!(g.eval_u8(255, 128, 0), g.eval([1.0, 128.0 / 255.0, 0.0]).map(color::to_u8));
}

#[test]
fn ranges_identity_and_validation() {
    // A preset at zero is nothing; a custom range at zero is kept.
    let mut c = ColorCorrection::default();
    c.preset_mut(ColorPreset::Reds);
    assert!(c.is_identity());
    c.tidy();
    assert!(c.colors.is_empty());
    c.colors.push(ColorRange::new(ColorTarget::Custom { hue: 200.0, width: 60.0 }));
    assert!(!c.is_identity());
    assert!(c.validate().is_ok());
    // preset_mut finds the existing entry.
    c.preset_mut(ColorPreset::Blues).hue = 10.0;
    c.preset_mut(ColorPreset::Blues).saturation = 0.5;
    assert_eq!(c.colors.len(), 2);
    assert_eq!(c.preset(ColorPreset::Blues).unwrap().hue, 10.0);

    let bad = |r: ColorRange| cc(|c| c.colors = vec![r]).validate().is_err();
    assert!(bad(range(ColorTarget::Custom { hue: 360.0, width: 60.0 }, |_| {})));
    assert!(bad(range(ColorTarget::Custom { hue: 10.0, width: 5.0 }, |_| {})));
    assert!(bad(range(ColorTarget::Preset(ColorPreset::Reds), |r| r.saturation = 2.0)));
    let twice = cc(|c| {
        c.colors = vec![ColorRange::new(ColorTarget::Preset(ColorPreset::Reds)), ColorRange::new(ColorTarget::Preset(ColorPreset::Reds))]
    });
    assert!(twice.validate().is_err());
    let many = cc(|c| c.colors = (0..17).map(|i| ColorRange::new(ColorTarget::Custom { hue: i as f32 * 10.0, width: 30.0 })).collect());
    assert!(many.validate().is_err());
}

#[test]
fn custom_range_survives_set_clip_color_and_bad_ranges_are_rejected() {
    let mut f = fx(1);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let picked = cc(|c| c.colors = vec![ColorRange::new(ColorTarget::Custom { hue: 25.0, width: 40.0 })]);
    f.tl.set_clip_color(v, Some(picked.clone())).unwrap();
    assert_eq!(f.tl.clip(v).unwrap().color, Some(picked));
    let before = f.tl.clone();
    let bad = cc(|c| c.colors = vec![ColorRange::new(ColorTarget::Custom { hue: 25.0, width: 400.0 })]);
    assert!(matches!(f.tl.set_clip_color(v, Some(bad)), Err(EditError::Invalid(_))));
    assert_eq!(f.tl, before);
    f.tl.validate().unwrap();
}

#[test]
fn color_ranges_json() {
    let c = cc(|c| {
        c.colors = vec![
            range(ColorTarget::Preset(ColorPreset::Blues), |r| r.saturation = -0.5),
            range(ColorTarget::Custom { hue: 25.0, width: 40.0 }, |r| r.hue = 10.0),
        ]
    });
    let v = serde_json::to_value(&c).unwrap();
    assert_eq!(
        v,
        json!({"colors":[{"target":"blues","saturation":-0.5},{"target":{"hue":25.0,"width":40.0},"hue":10.0}]})
    );
    assert_eq!(serde_json::from_value::<ColorCorrection>(v).unwrap(), c);
}
