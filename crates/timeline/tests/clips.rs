//! add_clip / move_clip / trim / split / delete.

mod common;
use ::timeline::*;
use common::*;

// ----------------------------------------------------------------------
// add_clip
// ----------------------------------------------------------------------

#[test]
fn add_clip_defaults_to_full_source_length() {
    let mut f = fx(3);
    let v = f.tl.add_clip(f.tracks[0], f.av, 0, None).unwrap();
    let a = f.tl.add_clip(f.tracks[1], f.wav, 15, None).unwrap();
    let i = f.tl.add_clip(f.tracks[2], f.png, 7, None).unwrap();
    let v = f.tl.clip(v).unwrap();
    assert_eq!((v.start, v.duration, v.source_in, v.kind), (0, 300, 0, ClipKind::Video));
    assert_eq!(v.media, f.av);
    assert_eq!(v.name, "av.mp4");
    let a = f.tl.clip(a).unwrap();
    assert_eq!((a.start, a.duration, a.kind, a.linked_audio), (15, 120, ClipKind::Audio, false));
    let i = f.tl.clip(i).unwrap();
    assert_eq!((i.start, i.duration, i.kind), (7, 150, ClipKind::Image)); // 5 s default
    assert_eq!(f.tl.duration(), 300);
    f.tl.validate().unwrap();
}

#[test]
fn add_clip_linked_audio_only_for_video_with_audio() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let v = f.tl.add_clip(t, f.av, 0, None).unwrap();
    let s = f.tl.add_clip(t, f.silent, 300, None).unwrap();
    let w = f.tl.add_clip(t, f.wav, 600, None).unwrap();
    let p = f.tl.add_clip(t, f.png, 720, None).unwrap();
    assert!(f.tl.clip(v).unwrap().linked_audio);
    assert!(f.tl.clip(v).unwrap().has_audio() && f.tl.clip(v).unwrap().has_picture());
    assert!(!f.tl.clip(s).unwrap().linked_audio);
    assert!(!f.tl.clip(s).unwrap().has_audio());
    assert!(f.tl.clip(w).unwrap().has_audio() && !f.tl.clip(w).unwrap().has_picture());
    assert!(!f.tl.clip(p).unwrap().has_audio() && f.tl.clip(p).unwrap().has_picture());
}

#[test]
fn add_clip_explicit_duration_and_source_in() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip_from(t, f.av, 10, 100, Some(50)).unwrap();
    let c = f.tl.clip(c).unwrap();
    assert_eq!((c.start, c.duration, c.source_in), (10, 50, 100));
    // source_in with default duration takes the rest of the source.
    let d = f.tl.add_clip_from(t, f.av, 1000, 250, None).unwrap();
    assert_eq!(f.tl.clip(d).unwrap().duration, 50);
    // Images ignore source_in and accept any duration.
    let i = f.tl.add_clip_from(t, f.png, 2000, 99, Some(100_000)).unwrap();
    let i = f.tl.clip(i).unwrap();
    assert_eq!((i.source_in, i.duration), (0, 100_000));
}

#[test]
fn add_clip_rejects_exceeding_source() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let (av, wav) = (f.av, f.wav);
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 300 }, |tl| tl.add_clip(t, av, 0, Some(301)));
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 50 }, |tl| {
        tl.add_clip_from(t, av, 0, 250, Some(51))
    });
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 120 }, |tl| tl.add_clip(t, wav, 0, Some(121)));
    // Exactly the source length is fine.
    f.tl.add_clip(t, av, 0, Some(300)).unwrap();
    // source_in at the very end leaves nothing.
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.add_clip_from(t, av, 1000, 300, None));
}

#[test]
fn add_clip_rejects_zero_or_negative_duration_and_negative_start() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let (av, png) = (f.av, f.png);
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.add_clip(t, av, 0, Some(0)));
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.add_clip(t, png, 0, Some(-5)));
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.add_clip(t, av, -1, None));
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.add_clip(t, png, -30, Some(10)));
}

#[test]
fn add_clip_rejects_media_shorter_than_one_frame() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let tiny = f.tl.add_media(audio(0.02)); // 0.6 frames at 30 fps
    assert_eq!(f.tl.media_frames(tiny).unwrap(), Some(0));
    assert_rejected(&mut f.tl, EditError::EmptyMedia, |tl| tl.add_clip(t, tiny, 0, None));
}

#[test]
fn add_clip_rejects_unknown_ids() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let av = f.av;
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(999)), |tl| tl.add_clip(TrackId(999), av, 0, None));
    assert_rejected(&mut f.tl, EditError::MediaNotFound(MediaId(999)), |tl| tl.add_clip(t, MediaId(999), 0, None));
}

#[test]
fn add_clip_rejects_overlap_but_allows_adjacent() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let (av, png) = (f.av, f.png);
    let a = f.tl.add_clip(t, png, 100, Some(50)).unwrap(); // [100,150)
    assert_rejected(&mut f.tl, EditError::Overlap(a), |tl| tl.add_clip(t, png, 149, Some(10)));
    assert_rejected(&mut f.tl, EditError::Overlap(a), |tl| tl.add_clip(t, png, 91, Some(10)));
    assert_rejected(&mut f.tl, EditError::Overlap(a), |tl| tl.add_clip(t, png, 110, Some(10)));
    assert_rejected(&mut f.tl, EditError::Overlap(a), |tl| tl.add_clip(t, av, 0, None)); // covers it
    let l = f.tl.add_clip(t, png, 90, Some(10)).unwrap(); // ends at 100
    let r = f.tl.add_clip(t, png, 150, Some(10)).unwrap(); // starts at 150
    assert_eq!(ids(&f.tl, t), vec![l, a, r]);
    assert_eq!(layout(&f.tl, t), vec![(90, 10), (100, 50), (150, 10)]);
}

#[test]
fn append_clip_goes_after_last_clip() {
    let mut f = fx(1);
    let t = f.tracks[0];
    f.tl.add_clip(t, f.png, 40, Some(20)).unwrap();
    let c = f.tl.append_clip(t, f.wav).unwrap();
    assert_eq!(f.tl.clip(c).unwrap().start, 60);
    assert_eq!(layout(&f.tl, t), vec![(40, 20), (60, 120)]);
}

#[test]
fn ids_are_unique_and_never_reused() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    f.tl.delete_clip(a).unwrap();
    let b = f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    assert_ne!(a, b);
    let t2 = f.tl.add_track(None, None);
    assert_ne!(t2.0, b.0);
    assert!(f.tl.media.iter().all(|m| m.id.0 != b.0 && m.id.0 != t2.0));
}

// ----------------------------------------------------------------------
// move_clip
// ----------------------------------------------------------------------

#[test]
fn move_clip_same_track_keeps_sorted_order() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    let b = f.tl.add_clip(t, f.png, 20, Some(10)).unwrap();
    let c = f.tl.add_clip(t, f.png, 40, Some(10)).unwrap();
    f.tl.move_clip(a, t, 100).unwrap();
    assert_eq!(ids(&f.tl, t), vec![b, c, a]);
    f.tl.move_clip(c, t, 0).unwrap();
    assert_eq!(ids(&f.tl, t), vec![c, b, a]);
    assert_eq!(layout(&f.tl, t), vec![(0, 10), (20, 10), (100, 10)]);
    // Moving within its own footprint (overlapping its old position) is fine.
    f.tl.move_clip(b, t, 25).unwrap();
    assert_eq!(f.tl.clip(b).unwrap().start, 25);
    f.tl.validate().unwrap();
}

#[test]
fn move_clip_across_tracks() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let a = f.tl.add_clip(t0, f.av, 0, None).unwrap();
    let b = f.tl.add_clip(t1, f.png, 0, Some(30)).unwrap();
    f.tl.move_clip(a, t1, 30).unwrap();
    assert_eq!(f.tl.clip_track(a).unwrap(), t1);
    assert!(f.tl.track(t0).unwrap().clips.is_empty());
    assert_eq!(ids(&f.tl, t1), vec![b, a]);
    let clip = f.tl.clip(a).unwrap();
    assert_eq!((clip.start, clip.duration, clip.source_in, clip.linked_audio), (30, 300, 0, true));
    f.tl.validate().unwrap();
}

#[test]
fn move_clip_rejections_leave_state_unchanged() {
    let mut f = fx(2);
    let (t0, t1) = (f.tracks[0], f.tracks[1]);
    let a = f.tl.add_clip(t0, f.png, 0, Some(10)).unwrap();
    let b = f.tl.add_clip(t0, f.png, 20, Some(10)).unwrap();
    let c = f.tl.add_clip(t1, f.png, 5, Some(10)).unwrap();
    assert_rejected(&mut f.tl, EditError::Overlap(b), |tl| tl.move_clip(a, t0, 15));
    assert_rejected(&mut f.tl, EditError::Overlap(b), |tl| tl.move_clip(a, t0, 29));
    assert_rejected(&mut f.tl, EditError::Overlap(c), |tl| tl.move_clip(a, t1, 0));
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.move_clip(a, t0, -1));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(TrackId(77)), |tl| tl.move_clip(a, TrackId(77), 0));
    assert_rejected(&mut f.tl, EditError::ClipNotFound(ClipId(77)), |tl| tl.move_clip(ClipId(77), t0, 0));
}

#[test]
fn move_clip_adjacent_is_allowed() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    let b = f.tl.add_clip(t, f.png, 50, Some(10)).unwrap();
    let c = f.tl.add_clip(t, f.png, 100, Some(10)).unwrap();
    f.tl.move_clip(b, t, 10).unwrap(); // touches a's end
    f.tl.move_clip(c, t, 20).unwrap(); // touches b's end
    assert_eq!(layout(&f.tl, t), vec![(0, 10), (10, 10), (20, 10)]);
    assert_eq!(ids(&f.tl, t), vec![a, b, c]);
    // Fits exactly in a hole between two clips.
    f.tl.move_clip(b, t, 200).unwrap();
    f.tl.move_clip(b, t, 10).unwrap();
    assert_eq!(ids(&f.tl, t), vec![a, b, c]);
}

// ----------------------------------------------------------------------
// trim_start / trim_end / set_duration
// ----------------------------------------------------------------------

#[test]
fn trim_start_tracks_source_in_and_keeps_right_edge() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip_from(t, f.av, 100, 50, Some(100)).unwrap(); // [100,200) src 50..150
    f.tl.trim_start(c, 130).unwrap();
    let clip = f.tl.clip(c).unwrap();
    assert_eq!((clip.start, clip.end(), clip.source_in, clip.duration), (130, 200, 80, 70));
    // Extend left again, up to the source start.
    f.tl.trim_start(c, 50).unwrap();
    let clip = f.tl.clip(c).unwrap();
    assert_eq!((clip.start, clip.end(), clip.source_in), (50, 200, 0));
    // The same source frame stays under the same timeline frame.
    assert_eq!(clip.source_frame_at(150), 100);
}

#[test]
fn trim_start_limits() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip_from(t, f.av, 100, 50, Some(100)).unwrap();
    // Before source start.
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 50 }, |tl| tl.trim_start(c, 49));
    // Before frame 0.
    let d = f.tl.add_clip_from(t, f.av, 5, 100, Some(10)).unwrap();
    assert_rejected(&mut f.tl, EditError::NegativeStart, |tl| tl.trim_start(d, -1));
    // Minimum 1 frame: start == end rejected, end-1 accepted.
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.trim_start(c, 200));
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.trim_start(c, 250));
    f.tl.trim_start(c, 199).unwrap();
    let clip = f.tl.clip(c).unwrap();
    assert_eq!((clip.duration, clip.source_in), (1, 149));
}

#[test]
fn trim_start_overlap_rejected() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(40)).unwrap();
    let b = f.tl.add_clip_from(t, f.av, 60, 100, Some(30)).unwrap();
    assert_rejected(&mut f.tl, EditError::Overlap(a), |tl| tl.trim_start(b, 39));
    f.tl.trim_start(b, 40).unwrap(); // adjacent
    assert_eq!(f.tl.clip(b).unwrap().source_in, 80);
}

#[test]
fn trim_end_limits() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip_from(t, f.av, 100, 50, Some(100)).unwrap(); // src end 150 of 300
    f.tl.trim_end(c, 350).unwrap(); // src 50..300: exactly the end
    assert_eq!(f.tl.clip(c).unwrap().duration, 250);
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 250 }, |tl| tl.trim_end(c, 351));
    f.tl.trim_end(c, 101).unwrap();
    assert_eq!(f.tl.clip(c).unwrap().duration, 1);
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.trim_end(c, 100));
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.trim_end(c, 0));
    // source_in unchanged by trim_end.
    assert_eq!(f.tl.clip(c).unwrap().source_in, 50);
}

#[test]
fn trim_end_overlap_rejected() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(40)).unwrap();
    let b = f.tl.add_clip(t, f.png, 60, Some(10)).unwrap();
    assert_rejected(&mut f.tl, EditError::Overlap(b), |tl| tl.trim_end(a, 61));
    f.tl.trim_end(a, 60).unwrap();
    assert_eq!(layout(&f.tl, t), vec![(0, 60), (60, 10)]);
}

#[test]
fn images_trim_without_limit_and_keep_source_in_zero() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let i = f.tl.add_clip(t, f.png, 1000, None).unwrap();
    f.tl.trim_end(i, 1_000_000).unwrap();
    f.tl.trim_start(i, 0).unwrap();
    let c = f.tl.clip(i).unwrap();
    assert_eq!((c.start, c.end(), c.source_in), (0, 1_000_000, 0));
    f.tl.trim_start(i, 500).unwrap();
    assert_eq!(f.tl.clip(i).unwrap().source_in, 0);
    f.tl.set_duration(i, 3).unwrap();
    assert_eq!(f.tl.clip(i).unwrap().end(), 503);
}

#[test]
fn set_duration_is_trim_end() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip_from(t, f.wav, 10, 20, Some(10)).unwrap();
    f.tl.set_duration(c, 100).unwrap(); // 20 + 100 = 120 = source end
    assert_rejected(&mut f.tl, EditError::OutOfSource { available: 100 }, |tl| tl.set_duration(c, 101));
    assert_rejected(&mut f.tl, EditError::EmptyClip, |tl| tl.set_duration(c, 0));
    assert_rejected(&mut f.tl, EditError::ClipNotFound(ClipId(4242)), |tl| tl.set_duration(ClipId(4242), 5));
}

// ----------------------------------------------------------------------
// split_clip
// ----------------------------------------------------------------------

#[test]
fn split_clip_source_in_and_ids() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip_from(t, f.av, 100, 30, Some(90)).unwrap(); // [100,190) src 30..120
    let (l, r) = f.tl.split_clip(c, 130).unwrap();
    assert_eq!(l, c);
    assert_ne!(r, c);
    let lc = f.tl.clip(l).unwrap().clone();
    let rc = f.tl.clip(r).unwrap().clone();
    assert_eq!((lc.start, lc.duration, lc.source_in), (100, 30, 30));
    assert_eq!((rc.start, rc.duration, rc.source_in), (130, 60, 60));
    assert!(lc.linked_audio && rc.linked_audio, "linked flag copied to both halves");
    assert_eq!((rc.media, rc.kind, &rc.name), (lc.media, lc.kind, &lc.name));
    assert_eq!(ids(&f.tl, t), vec![l, r]);
    // Each timeline frame maps to the same source frame as before the split.
    for fr in 100..190 {
        let clip = if fr < 130 { &lc } else { &rc };
        assert_eq!(clip.source_frame_at(fr), 30 + (fr - 100));
    }
    f.tl.validate().unwrap();
}

#[test]
fn split_clip_rejects_boundaries() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip(t, f.png, 10, Some(20)).unwrap();
    for at in [9, 10, 30, 31, -5] {
        assert_rejected(&mut f.tl, EditError::BadSplitPoint(at), |tl| tl.split_clip(c, at));
    }
    // 1-frame halves at both extremes.
    let (_, r) = f.tl.split_clip(c, 11).unwrap();
    let (_, r2) = f.tl.split_clip(r, 29).unwrap();
    assert_eq!(layout(&f.tl, t), vec![(10, 1), (11, 18), (29, 1)]);
    assert_eq!(f.tl.clip(r2).unwrap().source_in, 0, "images keep source_in 0");
    // A 1-frame clip can't be split at all.
    assert_rejected(&mut f.tl, EditError::BadSplitPoint(30), |tl| tl.split_clip(r2, 30));
}

#[test]
fn split_then_unlinked_video_stays_unlinked() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let c = f.tl.add_clip(t, f.silent, 0, None).unwrap();
    let (_, r) = f.tl.split_clip(c, 100).unwrap();
    assert!(!f.tl.clip(r).unwrap().linked_audio);
}

#[test]
fn split_in_the_middle_of_a_track_keeps_order() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    let b = f.tl.add_clip(t, f.png, 10, Some(10)).unwrap();
    let c = f.tl.add_clip(t, f.png, 20, Some(10)).unwrap();
    let (_, bb) = f.tl.split_clip(b, 15).unwrap();
    assert_eq!(ids(&f.tl, t), vec![a, b, bb, c]);
}

// ----------------------------------------------------------------------
// delete / queries / tracks
// ----------------------------------------------------------------------

#[test]
fn delete_clip_leaves_gap() {
    let mut f = fx(1);
    let t = f.tracks[0];
    let a = f.tl.add_clip(t, f.png, 0, Some(10)).unwrap();
    let b = f.tl.add_clip(t, f.png, 10, Some(10)).unwrap();
    let removed = f.tl.delete_clip(a).unwrap();
    assert_eq!(removed.id, a);
    assert_eq!(f.tl.gaps(t).unwrap(), vec![Gap { track: t, start: 0, end: 10 }]);
    assert_eq!(f.tl.clip(b).unwrap().start, 10);
    assert_rejected(&mut f.tl, EditError::ClipNotFound(a), |tl| tl.delete_clip(a));
}

#[test]
fn clips_at_and_snap_points() {
    let mut f = fx(3);
    let (t0, t1, t2) = (f.tracks[0], f.tracks[1], f.tracks[2]);
    let a = f.tl.add_clip(t0, f.png, 10, Some(10)).unwrap();
    let b = f.tl.add_clip(t2, f.png, 15, Some(10)).unwrap();
    let _ = t1;
    let at = |fr| f.tl.clips_at(fr).iter().map(|(i, c)| (*i, c.id)).collect::<Vec<_>>();
    assert_eq!(at(9), vec![]);
    assert_eq!(at(10), vec![(0, a)]);
    assert_eq!(at(15), vec![(0, a), (2, b)]);
    assert_eq!(at(20), vec![(2, b)]);
    assert_eq!(at(25), vec![]);
    assert_eq!(f.tl.snap_points(None), vec![0, 10, 15, 20, 25]);
    assert_eq!(f.tl.snap_points(Some(a)), vec![0, 15, 25]);
    assert!(f.tl.is_range_free(t0, 0, 10, None).unwrap());
    assert!(!f.tl.is_range_free(t0, 0, 11, None).unwrap());
    assert!(f.tl.is_range_free(t0, 0, 11, Some(a)).unwrap());
}

#[test]
fn track_management() {
    let mut f = fx(0);
    let a = f.tl.add_track(Some("A".into()), None);
    let b = f.tl.add_track(None, Some(0));
    let c = f.tl.add_track(None, Some(99)); // clamped to bottom
    let order = |tl: &Timeline| tl.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(order(&f.tl), vec![b, a, c]);
    assert_eq!(f.tl.track(a).unwrap().name, "A");
    assert_eq!(f.tl.track(b).unwrap().name, "Track 2");
    f.tl.move_track(c, 0).unwrap();
    assert_eq!(order(&f.tl), vec![c, b, a]);
    f.tl.move_track(c, 50).unwrap();
    assert_eq!(order(&f.tl), vec![b, a, c]);
    f.tl.set_track_muted(a, true).unwrap();
    f.tl.set_track_hidden(a, true).unwrap();
    assert!(f.tl.track(a).unwrap().muted && f.tl.track(a).unwrap().hidden);
    let clip = f.tl.add_clip(a, f.png, 0, None).unwrap();
    f.tl.remove_track(a).unwrap();
    assert_eq!(order(&f.tl), vec![b, c]);
    assert_eq!(f.tl.clip(clip).unwrap_err(), EditError::ClipNotFound(clip));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(a), |tl| tl.remove_track(a));
    assert_rejected(&mut f.tl, EditError::TrackNotFound(a), |tl| tl.move_track(a, 0));
}
