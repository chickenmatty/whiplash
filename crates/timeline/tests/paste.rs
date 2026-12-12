//! duplicate_clip / clear_range / paste_clips (copy-paste and Alt-drag).

mod common;
use ::timeline::*;
use common::*;

fn template(tl: &Timeline, clip: ClipId) -> ClipTemplate {
    ClipTemplate::from_clip(tl.clip(clip).unwrap(), 0, 0)
}

// ----------------------------------------------------------------------
// duplicate_clip
// ----------------------------------------------------------------------

#[test]
fn duplicate_copies_source_window_to_a_new_id() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let v = f.tl.add_clip_from(t0, f.av, 10, 30, Some(60)).unwrap();
    let d = f.tl.duplicate_clip(v, t1, 100).unwrap();
    assert_ne!(d, v);
    let (o, c) = (f.tl.clip(v).unwrap().clone(), f.tl.clip(d).unwrap().clone());
    assert_eq!((c.start, c.duration, c.source_in, c.kind, c.linked_audio), (100, 60, 30, ClipKind::Video, true));
    assert_eq!((o.start, o.duration), (10, 60));
    assert_eq!(f.tl.clip_track(d).unwrap(), t1);
    f.tl.validate().unwrap();
}

#[test]
fn duplicate_rejects_overlap_including_the_original() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip(t, f.av, 0, Some(60)).unwrap();
    assert_rejected(&mut f.tl, EditError::Overlap(v), |tl| tl.duplicate_clip(v, t, 30));
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.duplicate_clip(v, t, -1));
    assert_rejected(&mut f.tl, EditError::ClipNotFound(ClipId(999)), |tl| tl.duplicate_clip(ClipId(999), t, 100));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(999)), |tl| tl.duplicate_clip(v, TrackId(999), 100));
    // Right after it is fine.
    f.tl.duplicate_clip(v, t, 60).unwrap();
    assert_eq!(layout(&f.tl, t), vec![(0, 60), (60, 60)]);
}

// ----------------------------------------------------------------------
// clear_range
// ----------------------------------------------------------------------

#[test]
fn clear_range_removes_trims_and_splits() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.av, 0, Some(50)).unwrap(); // trimmed at its end
    let b = f.tl.add_clip(t, f.av, 50, Some(20)).unwrap(); // removed
    let c = f.tl.add_clip_from(t, f.av, 70, 100, Some(50)).unwrap(); // trimmed at its start
    assert_eq!(f.tl.clear_range(t, 40, 80).unwrap(), 3);
    assert_eq!(layout(&f.tl, t), vec![(0, 40), (80, 40)]);
    assert!(f.tl.clip(b).is_err());
    assert_eq!(f.tl.clip(a).unwrap().source_in, 0);
    assert_eq!(f.tl.clip(c).unwrap().source_in, 110);
    f.tl.validate().unwrap();

    // A clip spanning the range is split around it.
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip_from(t, f.av, 0, 10, Some(100)).unwrap();
    f.tl.clear_range(t, 30, 40).unwrap();
    assert_eq!(layout(&f.tl, t), vec![(0, 30), (40, 60)]);
    let right = f.tl.track(t).unwrap().clips[1].clone();
    assert_eq!(ids(&f.tl, t)[0], v);
    assert_ne!(right.id, v);
    assert_eq!(right.source_in, 50);
    f.tl.validate().unwrap();

    // Images keep source_in 0.
    let p = f.tl.add_clip(t, f.png, 200, Some(100)).unwrap();
    f.tl.clear_range(t, 200, 220).unwrap();
    let p = f.tl.clip(p).unwrap();
    assert_eq!((p.start, p.duration, p.source_in), (220, 80, 0));
}

#[test]
fn clear_range_empty_or_unknown() {
    let mut f = fx(1);
    let t = f.tracks[0];
    f.tl.add_clip(t, f.av, 0, Some(50)).unwrap();
    let before = f.tl.clone();
    assert_eq!(f.tl.clear_range(t, 60, 90).unwrap(), 0);
    assert_eq!(f.tl.clear_range(t, 20, 20).unwrap(), 0);
    assert_eq!(f.tl, before);
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(999)), |tl| tl.clear_range(TrackId(999), 0, 10));
}

// ----------------------------------------------------------------------
// paste_clips
// ----------------------------------------------------------------------

#[test]
fn paste_into_empty_space() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip_from(t, f.av, 0, 20, Some(40)).unwrap();
    let tpl = template(&f.tl, v);
    let ids = f.tl.paste_clips(t, 100, &[tpl]).unwrap();
    assert_eq!(ids.len(), 1);
    let c = f.tl.clip(ids[0]).unwrap();
    assert_eq!((c.start, c.duration, c.source_in, c.linked_audio), (100, 40, 20, true));
    assert_eq!(layout(&f.tl, t), vec![(0, 40), (100, 40)]);
    f.tl.validate().unwrap();
}

#[test]
fn paste_overwrites_what_it_covers() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.av, 0, Some(100)).unwrap();
    let w = f.tl.add_clip(f.tracks[0], f.wav, 100, Some(30)).unwrap();
    let tpl = ClipTemplate::from_clip(f.tl.clip(w).unwrap(), 0, 0);
    // 30 frames at 50 cut `a` into [0,50) + [80,100); the wav at 100 is
    // untouched.
    let ids = f.tl.paste_clips(t, 50, &[tpl.clone()]).unwrap();
    assert_eq!(layout(&f.tl, t), vec![(0, 50), (50, 30), (80, 20), (100, 30)]);
    assert_eq!(f.tl.track(t).unwrap().clips[1].id, ids[0]);
    assert_eq!(f.tl.clip(a).unwrap().duration, 50);
    f.tl.validate().unwrap();

    // Pasting over the very clip it was copied from replaces it.
    let ids2 = f.tl.paste_clips(t, 100, &[tpl]).unwrap();
    assert!(f.tl.clip(w).is_err());
    assert_eq!(f.tl.clip(ids2[0]).unwrap().start, 100);
    f.tl.validate().unwrap();
}

#[test]
fn paste_keeps_arrangement_across_tracks_and_adds_missing_tracks() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let v = f.tl.add_clip(t0, f.av, 10, Some(30)).unwrap();
    let w = f.tl.add_clip(t1, f.wav, 25, Some(20)).unwrap();
    let tpls = ClipTemplate::from_clips([(0, f.tl.clip(v).unwrap()), (1, f.tl.clip(w).unwrap())]);
    assert_eq!(tpls.iter().map(|t| (t.offset, t.track_offset)).collect::<Vec<_>>(), vec![(0, 0), (15, 1)]);
    // Paste starting on the second (last) track: needs one more track.
    let ids = f.tl.paste_clips(t1, 200, &tpls).unwrap();
    assert_eq!(f.tl.tracks.len(), 3);
    let t2 = f.tl.tracks[2].id;
    assert_eq!(f.tl.clip_track(ids[0]).unwrap(), t1);
    assert_eq!(f.tl.clip_track(ids[1]).unwrap(), t2);
    assert_eq!(f.tl.clip(ids[0]).unwrap().start, 200);
    assert_eq!(f.tl.clip(ids[1]).unwrap().start, 215);
    f.tl.validate().unwrap();
}

#[test]
fn paste_keeps_separated_audio_kind() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip(t, f.av, 0, Some(30)).unwrap();
    let a = f.tl.separate_audio(v).unwrap();
    let tpl = template(&f.tl, a);
    let ids = f.tl.paste_clips(t, 100, &[tpl]).unwrap();
    let c = f.tl.clip(ids[0]).unwrap();
    assert_eq!((c.kind, c.media, c.linked_audio), (ClipKind::Audio, f.av, false));
}

#[test]
fn paste_failures_leave_the_document_unchanged() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip(t, f.av, 0, Some(30)).unwrap();
    let good = template(&f.tl, v);
    assert_rejected(&mut f.tl, EditError::Invalid("nothing to paste".into()), |tl| tl.paste_clips(t, 0, &[]));
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.paste_clips(t, -5, &[good.clone()]));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(999)), |tl| tl.paste_clips(TrackId(999), 0, &[good.clone()]));
    let bad_media = ClipTemplate { media: MediaId(999), ..good.clone() };
    assert_rejected(&mut f.tl, EditError::MediaNotFound(MediaId(999)), |tl| tl.paste_clips(t, 0, &[bad_media]));
    let too_long = ClipTemplate { source_in: 290, ..good.clone() };
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 10 }, |tl| tl.paste_clips(t, 0, &[too_long]));
    let empty = ClipTemplate { duration: 0, ..good.clone() };
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.paste_clips(t, 0, &[empty]));
    let wrong_kind = ClipTemplate { media: f.png, ..good.clone() };
    assert!(matches!(f.tl.clone().paste_clips(t, 0, &[wrong_kind]), Err(EditError::Invalid(_))));
    let silent_audio = ClipTemplate { media: f.silent, kind: ClipKind::Audio, linked_audio: false, ..good.clone() };
    assert!(matches!(f.tl.clone().paste_clips(t, 0, &[silent_audio]), Err(EditError::Invalid(_))));
    let overlapping = vec![good.clone(), ClipTemplate { offset: 10, ..good.clone() }];
    assert_rejected(&mut f.tl, EditError::Invalid("pasted clips overlap each other".into()), |tl| {
        tl.paste_clips(t, 100, &overlapping)
    });
}

// ----------------------------------------------------------------------
// Through the Editor: one undo step each
// ----------------------------------------------------------------------

#[test]
fn paste_and_duplicate_undo_in_one_step() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.av, 0, Some(100)).unwrap();
    let b = f.tl.add_clip(t, f.av, 100, Some(50)).unwrap();
    let mut ed = Editor::new(f.tl.clone());
    let original = ed.timeline().clone();
    let tpl = template(ed.timeline(), b);

    // Overwrite into the middle of `a` (splits it) and over part of `b`.
    let out = ed.apply(&Command::PasteClips { track: t, start: 80, clips: vec![tpl.clone()] }).unwrap();
    let Outcome::Clips { clips } = out else { panic!("{out:?}") };
    assert_eq!(layout(ed.timeline(), t), vec![(0, 80), (80, 50), (130, 20)]);
    assert!(ed.undo());
    assert_eq!(*ed.timeline(), original);
    assert!(ed.redo());
    assert!(ed.timeline().clip(clips[0]).is_ok());
    assert!(ed.undo());

    // A paste that adds a track undoes the track too.
    let two = ClipTemplate { track_offset: 1, ..tpl };
    ed.apply(&Command::PasteClips { track: t, start: 0, clips: vec![two] }).unwrap();
    assert_eq!(ed.timeline().tracks.len(), 2);
    assert!(ed.undo());
    assert_eq!(*ed.timeline(), original);

    let out = ed.apply(&Command::DuplicateClip { clip: a, track: t, start: 200 }).unwrap();
    assert!(matches!(out, Outcome::Clip { .. }));
    assert_eq!(layout(ed.timeline(), t), vec![(0, 100), (100, 50), (200, 100)]);
    assert!(ed.undo());
    assert_eq!(*ed.timeline(), original);

    // Failed commands don't create undo steps.
    assert!(ed.apply(&Command::DuplicateClip { clip: a, track: t, start: 50 }).is_err());
    assert_eq!(*ed.timeline(), original);
    assert!(ed.can_redo());
}
