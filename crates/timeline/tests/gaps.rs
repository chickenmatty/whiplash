//! Gap detection and deletion.

mod common;
use ::timeline::*;
use common::*;

fn g(track: TrackId, start: Frame, end: Frame) -> Gap {
    Gap { track, start, end }
}

/// Track 0: [10,20) [30,40) [40,50) [70,80)  — leading gap, middle gaps, adjacent pair
/// Track 1: [0,25) [50,60)
/// Track 2: empty
fn three_tracks() -> Fx {
    let mut f = fx(3);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    for (s, d) in [(10, 10), (30, 10), (40, 10), (70, 10)] {
        f.tl.add_clip(t0, f.png, s, Some(d)).unwrap();
    }
    f.tl.add_clip(t1, f.png, 0, Some(25)).unwrap();
    f.tl.add_clip_from(t1, f.av, 50, 200, Some(10)).unwrap();
    f
}

fn assert_no_overlaps(tl: &Timeline) {
    tl.validate().unwrap();
    for t in &tl.tracks {
        for w in t.clips.windows(2) {
            assert!(w[0].end() <= w[1].start);
        }
    }
}

#[test]
fn gap_detection() {
    let f = three_tracks();
    let (t0, t1, t2) = (f.tracks[0], f.tracks[1], f.tracks[2]);
    assert_eq!(f.tl.gaps(t0).unwrap(), vec![g(t0, 0, 10), g(t0, 20, 30), g(t0, 50, 70)]);
    assert_eq!(f.tl.gaps(t1).unwrap(), vec![g(t1, 25, 50)]);
    assert_eq!(f.tl.gaps(t2).unwrap(), vec![]);
    assert_eq!(f.tl.all_gaps().len(), 4);
    assert_eq!(f.tl.all_gaps()[3], g(t1, 25, 50));
    assert!(f.tl.gaps(f.tracks[0]).unwrap().iter().all(|g| !g.is_empty()));
    assert_eq!(g(t0, 50, 70).len(), 20);
    assert_eq!(f.tl.gaps(TrackId(999)).unwrap_err(), EditError::TrackNotFound(TrackId(999)));
}

#[test]
fn no_trailing_gap() {
    let f = three_tracks();
    let t0 = f.tracks[0];
    assert_eq!(f.tl.gap_at(t0, 80).unwrap(), None);
    assert_eq!(f.tl.gap_at(t0, 10_000).unwrap(), None);
}

#[test]
fn gap_at_boundaries() {
    let f = three_tracks();
    let t0 = f.tracks[0];
    assert_eq!(f.tl.gap_at(t0, 0).unwrap(), Some(g(t0, 0, 10)));
    assert_eq!(f.tl.gap_at(t0, 9).unwrap(), Some(g(t0, 0, 10)));
    assert_eq!(f.tl.gap_at(t0, 10).unwrap(), None); // clip starts
    assert_eq!(f.tl.gap_at(t0, 20).unwrap(), Some(g(t0, 20, 30)));
    assert_eq!(f.tl.gap_at(t0, 29).unwrap(), Some(g(t0, 20, 30)));
    assert_eq!(f.tl.gap_at(t0, 40).unwrap(), None); // between adjacent clips
    assert_eq!(f.tl.gap_at(t0, -1).unwrap(), None);
}

#[test]
fn delete_gap_shifts_only_later_clips_on_that_track() {
    let mut f = three_tracks();
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let before_t1 = f.tl.track(t1).unwrap().clone();
    let order = ids(&f.tl, t0);
    let gap = f.tl.delete_gap(t0, 25).unwrap();
    assert_eq!(gap, g(t0, 20, 30));
    assert_eq!(layout(&f.tl, t0), vec![(10, 10), (20, 10), (30, 10), (60, 10)]);
    assert_eq!(ids(&f.tl, t0), order);
    assert_eq!(*f.tl.track(t1).unwrap(), before_t1, "other tracks untouched");
    assert_no_overlaps(&f.tl);
}

#[test]
fn delete_leading_gap() {
    let mut f = three_tracks();
    let t0 = f.tracks[0];
    assert_eq!(f.tl.delete_gap(t0, 0).unwrap(), g(t0, 0, 10));
    assert_eq!(layout(&f.tl, t0), vec![(0, 10), (20, 10), (30, 10), (60, 10)]);
}

#[test]
fn delete_gap_preserves_source_in() {
    let mut f = three_tracks();
    let t1 = f.tracks[1];
    f.tl.delete_gap(t1, 30).unwrap();
    let c = &f.tl.track(t1).unwrap().clips[1];
    assert_eq!((c.start, c.duration, c.source_in), (25, 10, 200));
}

#[test]
fn delete_gap_outside_gap_errors() {
    let mut f = three_tracks();
    let t0 = f.tracks[0];
    for frame in [10, 15, 40, 45, 80, 500, -3] {
        assert_rejected(&mut f.tl, EditError::NoGap { track: t0, frame }, |tl| tl.delete_gap(t0, frame));
    }
    let t2 = f.tracks[2];
    assert_rejected(&mut f.tl, EditError::NoGap { track: t2, frame: 0 }, |tl| tl.delete_gap(t2, 0));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(999)), |tl| tl.delete_gap(TrackId(999), 0));
}

#[test]
fn delete_all_gaps_in_track_packs_from_zero() {
    let mut f = three_tracks();
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let before_t1 = f.tl.track(t1).unwrap().clone();
    let order = ids(&f.tl, t0);
    assert_eq!(f.tl.delete_all_gaps_in_track(t0).unwrap(), 3);
    assert_eq!(layout(&f.tl, t0), vec![(0, 10), (10, 10), (20, 10), (30, 10)]);
    assert_eq!(ids(&f.tl, t0), order);
    assert_eq!(*f.tl.track(t1).unwrap(), before_t1);
    assert_eq!(f.tl.gaps(t0).unwrap(), vec![]);
    // Idempotent.
    let snapshot = f.tl.clone();
    assert_eq!(f.tl.delete_all_gaps_in_track(t0).unwrap(), 0);
    assert_eq!(f.tl, snapshot);
    assert_no_overlaps(&f.tl);
}

#[test]
fn delete_all_gaps_across_tracks() {
    let mut f = three_tracks();
    let (t0, t1, t2) = (f.tracks[0], f.tracks[1], f.tracks[2]);
    assert_eq!(f.tl.delete_all_gaps(), 4);
    assert_eq!(layout(&f.tl, t0), vec![(0, 10), (10, 10), (20, 10), (30, 10)]);
    assert_eq!(layout(&f.tl, t1), vec![(0, 25), (25, 10)]);
    assert_eq!(layout(&f.tl, t2), vec![]);
    assert!(f.tl.all_gaps().is_empty());
    assert_eq!(f.tl.delete_all_gaps(), 0);
    assert_no_overlaps(&f.tl);
}

#[test]
fn adjacent_clips_have_no_gaps() {
    let mut f = fx(1);
    let t = f.tracks[0];
    f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    f.tl.add_clip(t, f.png, 10, Some(10)).unwrap();
    f.tl.add_clip(t, f.png, 20, Some(10)).unwrap();
    assert!(f.tl.gaps(t).unwrap().is_empty());
    let snapshot = f.tl.clone();
    assert_eq!(f.tl.delete_all_gaps_in_track(t).unwrap(), 0);
    assert_eq!(f.tl, snapshot);
    assert_rejected(&mut f.tl, EditError::NoGap { track: t, frame: 10 }, |tl| tl.delete_gap(t, 10));
}

#[test]
fn linked_clip_stays_in_sync_while_separated_do_not() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let linked = f.tl.add_clip(t0, f.av, 50, None).unwrap();
    f.tl.delete_gap(t0, 0).unwrap();
    let c = f.tl.clip(linked).unwrap();
    assert!(c.linked_audio && c.start == 0, "audio is the same clip, so it moved too");
    // After separation, closing a gap on the video track leaves the audio.
    f.tl.move_clip(linked, t0, 30).unwrap();
    let a = f.tl.separate_audio(linked).unwrap();
    assert_eq!(f.tl.clip_track(a).unwrap(), t1);
    f.tl.delete_gap(t0, 0).unwrap();
    assert_eq!(f.tl.clip(linked).unwrap().start, 0);
    assert_eq!(f.tl.clip(a).unwrap().start, 30);
}
