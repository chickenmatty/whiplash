//! Linked A/V and separate_audio.

mod common;
use ::timeline::*;
use common::*;

#[test]
fn audio_clip_has_identical_timing_and_goes_below_when_free() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let v = f.tl.add_clip_from(t0, f.av, 40, 25, Some(100)).unwrap();
    let a = f.tl.separate_audio(v).unwrap();
    assert_eq!(f.tl.tracks.len(), 2, "no new track when the one below is free");
    assert_eq!(f.tl.clip_track(a).unwrap(), t1);
    let vc = f.tl.clip(v).unwrap().clone();
    let ac = f.tl.clip(a).unwrap().clone();
    assert_eq!((ac.start, ac.duration, ac.source_in), (vc.start, vc.duration, vc.source_in));
    assert_eq!((ac.kind, ac.media, ac.linked_audio), (ClipKind::Audio, f.av, false));
    assert_eq!(ac.name, "av.mp4 (audio)");
    assert!(!vc.linked_audio && !vc.has_audio() && vc.has_picture());
    assert_ne!(a, v);
    f.tl.validate().unwrap();
}

#[test]
fn track_below_free_in_range_even_with_other_clips() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let v = f.tl.add_clip_from(t0, f.av, 100, 0, Some(50)).unwrap();
    let x = f.tl.add_clip(t1, f.png, 0, Some(100)).unwrap(); // ends where v starts
    let y = f.tl.add_clip(t1, f.png, 150, Some(10)).unwrap(); // starts where v ends
    let a = f.tl.separate_audio(v).unwrap();
    assert_eq!(f.tl.tracks.len(), 2);
    assert_eq!(ids(&f.tl, t1), vec![x, a, y]);
}

#[test]
fn new_track_inserted_directly_below_when_occupied() {
    let mut f = fx(3);
    let (t0, t1, t2) = (f.tracks[0], f.tracks[1], f.tracks[2]);
    let v = f.tl.add_clip(t0, f.av, 0, None).unwrap();
    f.tl.add_clip(t1, f.png, 299, Some(10)).unwrap(); // overlaps last frame
    let a = f.tl.separate_audio(v).unwrap();
    let order: Vec<_> = f.tl.tracks.iter().map(|t| t.id).collect();
    assert_eq!(order.len(), 4);
    assert_eq!(order[0], t0);
    assert_eq!(order[2], t1);
    assert_eq!(order[3], t2);
    assert_eq!(f.tl.clip_track(a).unwrap(), order[1]);
    assert_eq!(ids(&f.tl, order[1]), vec![a]);
    f.tl.validate().unwrap();
}

#[test]
fn new_track_created_when_clip_is_on_bottom_track() {
    let mut f = fx(1);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let a = f.tl.separate_audio(v).unwrap();
    assert_eq!(f.tl.tracks.len(), 2);
    assert_eq!(f.tl.clip_track(a).unwrap(), f.tl.tracks[1].id);
}

#[test]
fn second_call_and_non_linked_clips_error() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip(t, f.av, 0, None).unwrap();
    let s = f.tl.add_clip(t, f.silent, 300, None).unwrap();
    let w = f.tl.add_clip(t, f.wav, 600, None).unwrap();
    let p = f.tl.add_clip(t, f.png, 720, None).unwrap();
    let a = f.tl.separate_audio(v).unwrap();
    for c in [v, s, w, p, a] {
        assert_rejected(&mut f.tl, EditError::NotLinked(c), |tl| tl.separate_audio(c));
    }
    assert_rejected(&mut f.tl, EditError::ClipNotFound(ClipId(999)), |tl| tl.separate_audio(ClipId(999)));
}

#[test]
fn separated_clips_are_independent() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let v = f.tl.add_clip(t0, f.av, 0, None).unwrap();
    let a = f.tl.separate_audio(v).unwrap();
    f.tl.move_clip(a, t1, 30).unwrap();
    assert_eq!(f.tl.clip(v).unwrap().start, 0);
    f.tl.trim_start(v, 60).unwrap();
    assert_eq!(f.tl.clip(a).unwrap().source_in, 0);
    assert_eq!(f.tl.clip(v).unwrap().source_in, 60);
    f.tl.trim_end(a, 100).unwrap();
    assert_eq!(f.tl.clip(v).unwrap().end(), 300);
    assert_eq!(f.tl.clip(a).unwrap().duration, 70);
    f.tl.delete_clip(v).unwrap();
    assert!(f.tl.clip(a).is_ok());
    // Audio clips from video media are still bounded by the source.
    assert_eq!(f.tl.trim_end(a, 331).unwrap_err(), EditError::OutOfSource { available: 300 });
    f.tl.trim_end(a, 330).unwrap();
}

#[test]
fn separating_split_halves() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let v = f.tl.add_clip(t0, f.av, 0, None).unwrap();
    let (l, r) = f.tl.split_clip(v, 120).unwrap();
    let al = f.tl.separate_audio(l).unwrap();
    let ar = f.tl.separate_audio(r).unwrap();
    assert_eq!(f.tl.tracks.len(), 2, "both halves fit on the track below");
    assert_eq!(ids(&f.tl, t1), vec![al, ar]);
    assert_eq!(layout(&f.tl, t1), vec![(0, 120), (120, 180)]);
    assert_eq!(f.tl.clip(ar).unwrap().source_in, 120);
    assert!(!f.tl.clip(l).unwrap().linked_audio && !f.tl.clip(r).unwrap().linked_audio);
    f.tl.validate().unwrap();
}

#[test]
fn separating_only_one_half_keeps_other_linked() {
    let mut f = fx(1);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let (l, r) = f.tl.split_clip(v, 100).unwrap();
    f.tl.separate_audio(r).unwrap();
    assert!(f.tl.clip(l).unwrap().linked_audio);
    assert!(!f.tl.clip(r).unwrap().linked_audio);
}
