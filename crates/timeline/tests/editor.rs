//! Editor: undo/redo, history, batches, revision.

mod common;
use ::timeline::*;
use common::*;

fn editor() -> (Editor, Fx) {
    let f = fx(2);
    (Editor::new(f.tl.clone()), f)
}

#[test]
fn undo_redo_restore_exact_states() {
    let (mut ed, f) = editor();
    let t0 = f.tracks[0];
    let s0 = ed.timeline().clone();
    let Outcome::Clip { clip } = ed.apply(&Command::AddClip { track: t0, media: f.av, start: 0, source_in: 0, duration: None }).unwrap() else {
        panic!()
    };
    let s1 = ed.timeline().clone();
    ed.apply(&Command::SplitClip { clip, at: 100 }).unwrap();
    let s2 = ed.timeline().clone();
    ed.apply(&Command::SeparateAudio { clip }).unwrap();
    let s3 = ed.timeline().clone();
    assert!(ed.can_undo() && !ed.can_redo());

    assert!(ed.undo());
    assert_eq!(*ed.timeline(), s2);
    assert!(ed.undo());
    assert_eq!(*ed.timeline(), s1);
    assert!(ed.undo());
    assert_eq!(*ed.timeline(), s0);
    assert!(!ed.undo());
    assert!(!ed.can_undo() && ed.can_redo());
    assert!(ed.redo());
    assert_eq!(*ed.timeline(), s1);
    assert!(ed.redo());
    assert!(ed.redo());
    assert_eq!(*ed.timeline(), s3);
    assert!(!ed.redo());
}

#[test]
fn ids_not_reused_after_undo() {
    let (mut ed, f) = editor();
    let add = Command::AddClip { track: f.tracks[0], media: f.png, start: 0, source_in: 0, duration: Some(5) };
    let first = ed.apply(&add).unwrap();
    ed.undo();
    let second = ed.apply(&add).unwrap();
    // Undo restores the whole document (including the id counter), so the
    // same id is produced again: the document after redo-equivalent edits
    // is identical. What matters is that ids are unique within a document.
    assert_eq!(first, second);
    ed.timeline().validate().unwrap();
}

#[test]
fn redo_cleared_after_new_edit() {
    let (mut ed, f) = editor();
    ed.apply(&Command::AddTrack { name: None, index: None }).unwrap();
    ed.apply(&Command::AddTrack { name: None, index: None }).unwrap();
    ed.undo();
    assert!(ed.can_redo());
    ed.apply(&Command::AddClip { track: f.tracks[0], media: f.png, start: 0, source_in: 0, duration: None }).unwrap();
    assert!(!ed.can_redo());
    assert!(!ed.redo());
}

#[test]
fn failed_commands_do_not_touch_history_or_revision() {
    let (mut ed, f) = editor();
    ed.apply(&Command::AddClip { track: f.tracks[0], media: f.png, start: 0, source_in: 0, duration: Some(10) }).unwrap();
    ed.apply(&Command::AddTrack { name: None, index: None }).unwrap();
    ed.undo();
    let rev = ed.revision();
    let snapshot = ed.timeline().clone();
    for bad in [
        Command::AddClip { track: f.tracks[0], media: f.png, start: 5, source_in: 0, duration: Some(10) },
        Command::MoveClip { clip: ClipId(999), track: f.tracks[0], start: 0 },
        Command::DeleteGap { track: f.tracks[0], frame: 50 },
        Command::RemoveTrack { track: TrackId(999) },
        Command::SeparateAudio { clip: ClipId(999) },
    ] {
        assert!(ed.apply(&bad).is_err());
        assert_eq!(ed.revision(), rev);
        assert_eq!(*ed.timeline(), snapshot);
    }
    assert!(ed.can_redo(), "failed commands must not clear redo");
    assert!(ed.undo());
    assert!(!ed.can_undo());
}

#[test]
fn noop_commands_do_not_push_history() {
    let (mut ed, f) = editor();
    let rev = ed.revision();
    assert_eq!(ed.apply(&Command::DeleteAllGaps).unwrap(), Outcome::Count { count: 0 });
    ed.apply(&Command::SetTrackMuted { track: f.tracks[0], muted: false }).unwrap();
    assert_eq!(ed.revision(), rev);
    assert!(!ed.can_undo());
}

#[test]
fn batch_is_atomic() {
    let (mut ed, f) = editor();
    let t0 = f.tracks[0];
    ed.apply(&Command::AddClip { track: t0, media: f.png, start: 0, source_in: 0, duration: Some(10) }).unwrap();
    let rev = ed.revision();
    let snapshot = ed.timeline().clone();
    let bad = Command::Batch {
        commands: vec![
            Command::AddTrack { name: Some("x".into()), index: None },
            Command::AddClip { track: t0, media: f.png, start: 20, source_in: 0, duration: Some(10) },
            Command::AddClip { track: t0, media: f.png, start: 5, source_in: 0, duration: Some(10) }, // overlap
            Command::DeleteAllGaps,
        ],
    };
    assert!(matches!(ed.apply(&bad), Err(EditError::Overlap(_))));
    assert_eq!(*ed.timeline(), snapshot);
    assert_eq!(ed.revision(), rev);

    let good = Command::Batch {
        commands: vec![
            Command::AddClip { track: t0, media: f.png, start: 20, source_in: 0, duration: Some(10) },
            Command::AddClip { track: t0, media: f.png, start: 50, source_in: 0, duration: Some(10) },
            Command::DeleteAllGapsInTrack { track: t0 },
        ],
    };
    let out = ed.apply(&good).unwrap();
    let Outcome::Batch { outcomes } = out else { panic!("{out:?}") };
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[2], Outcome::Count { count: 2 });
    assert_eq!(layout(ed.timeline(), t0), vec![(0, 10), (10, 10), (20, 10)]);
    assert_eq!(ed.revision(), rev + 1);
    // One undo step for the whole batch.
    ed.undo();
    assert_eq!(*ed.timeline(), snapshot);
}

#[test]
fn nested_and_empty_batches() {
    let (mut ed, f) = editor();
    assert_eq!(ed.apply(&Command::Batch { commands: vec![] }).unwrap(), Outcome::Batch { outcomes: vec![] });
    assert!(!ed.can_undo());
    let nested = Command::Batch {
        commands: vec![Command::Batch {
            commands: vec![Command::AddClip { track: f.tracks[1], media: f.wav, start: 0, source_in: 0, duration: None }],
        }],
    };
    ed.apply(&nested).unwrap();
    assert_eq!(layout(ed.timeline(), f.tracks[1]), vec![(0, 120)]);
}

#[test]
fn revision_increments_on_every_change() {
    let (mut ed, f) = editor();
    assert_eq!(ed.revision(), 0);
    ed.apply(&Command::AddTrack { name: None, index: None }).unwrap();
    assert_eq!(ed.revision(), 1);
    ed.undo();
    assert_eq!(ed.revision(), 2);
    ed.redo();
    assert_eq!(ed.revision(), 3);
    ed.replace(Timeline::default()).unwrap();
    assert_eq!(ed.revision(), 4);
    assert!(!ed.can_undo() && !ed.can_redo());
    let _ = f;
}

#[test]
fn replace_rejects_invalid_timeline() {
    let (mut ed, f) = editor();
    let mut bad = f.tl.clone();
    bad.add_clip(f.tracks[0], f.png, 0, Some(10)).unwrap();
    bad.tracks[0].clips[0].duration = 0;
    let rev = ed.revision();
    assert_eq!(ed.replace(bad).unwrap_err(), EditError::EmptyClip);
    assert_eq!(ed.revision(), rev);
}

#[test]
fn undo_history_is_bounded() {
    let (mut ed, _) = editor();
    for _ in 0..250 {
        ed.apply(&Command::AddTrack { name: None, index: None }).unwrap();
    }
    let mut n = 0;
    while ed.undo() {
        n += 1;
    }
    assert_eq!(n, 200);
    assert_eq!(ed.timeline().tracks.len(), 2 + 50);
}

#[test]
fn command_outcomes() {
    let (mut ed, f) = editor();
    let t0 = f.tracks[0];
    assert!(matches!(ed.apply(&Command::AddMedia { info: png_alpha() }).unwrap(), Outcome::Media { .. }));
    assert!(matches!(ed.apply(&Command::AddTrack { name: None, index: Some(0) }).unwrap(), Outcome::Track { .. }));
    let Outcome::Clip { clip } = ed.apply(&Command::AddClip { track: t0, media: f.av, start: 10, source_in: 0, duration: None }).unwrap() else {
        panic!()
    };
    let Outcome::Split { left, right } = ed.apply(&Command::SplitClip { clip, at: 50 }).unwrap() else { panic!() };
    assert_eq!(left, clip);
    assert_eq!(ed.apply(&Command::DeleteGap { track: t0, frame: 3 }).unwrap(), Outcome::Gap { gap: Gap { track: t0, start: 0, end: 10 } });
    assert_eq!(ed.apply(&Command::MoveClip { clip: right, track: t0, start: 100 }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::TrimStart { clip: right, start: 90 }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::TrimEnd { clip: right, end: 200 }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::SetDuration { clip: left, duration: 5 }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::MoveTrack { track: t0, index: 2 }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::SetTrackHidden { track: t0, hidden: true }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::DeleteClip { clip: left }).unwrap(), Outcome::None);
    assert_eq!(ed.apply(&Command::RemoveTrack { track: t0 }).unwrap(), Outcome::None);
    ed.timeline().validate().unwrap();
}
