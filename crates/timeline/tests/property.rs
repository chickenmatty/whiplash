//! Randomized command sequences: invariants must hold after every command,
//! failed commands must be no-ops, and undo must walk back through exactly
//! the states that were produced.

mod common;
use ::timeline::*;
use common::*;

/// xorshift64* — deterministic, no dependencies.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo) as u64) as i64
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> Option<T> {
        if xs.is_empty() { None } else { Some(xs[self.below(xs.len() as u64) as usize]) }
    }
}

fn clip_ids(tl: &Timeline) -> Vec<ClipId> {
    tl.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id)).collect()
}

fn track_ids(tl: &Timeline) -> Vec<TrackId> {
    tl.tracks.iter().map(|t| t.id).collect()
}

fn random_command(rng: &mut Rng, tl: &Timeline, media: &[MediaId], depth: u32) -> Command {
    let clip = clip_ids(tl);
    let tracks = track_ids(tl);
    let clip = if rng.chance(5) { Some(ClipId(9999)) } else { rng.pick(&clip) }.unwrap_or(ClipId(9999));
    let track = if rng.chance(5) { Some(TrackId(9999)) } else { rng.pick(&tracks) }.unwrap_or(TrackId(9999));
    let m = rng.pick(media).unwrap();
    let frame = |rng: &mut Rng| if rng.chance(5) { rng.range(-20, 0) } else { rng.range(0, 900) };
    // Frames relative to the chosen clip make edge cases (boundaries,
    // adjacency, off-by-one) much more likely than uniform frames.
    let near = |rng: &mut Rng, tl: &Timeline| match tl.clip(clip) {
        Ok(c) => *[c.start, c.end(), c.start + 1, c.end() - 1, c.start - 1, c.end() + 1, c.start + c.duration / 2]
            .get(rng.below(7) as usize)
            .unwrap(),
        Err(_) => rng.range(0, 900),
    };
    match rng.below(if depth > 0 { 19 } else { 20 }) {
        0 | 1 => Command::AddClip {
            track,
            media: m,
            start: frame(rng),
            source_in: if rng.chance(30) { rng.range(0, 320) } else { 0 },
            duration: if rng.chance(50) { Some(rng.range(-2, 320)) } else { None },
        },
        2 => Command::DeleteClip { clip },
        3 | 4 => {
            let start = if rng.chance(50) { frame(rng) } else { near(rng, tl) };
            Command::MoveClip { clip, track, start }
        }
        5 => Command::TrimStart { clip, start: if rng.chance(70) { near(rng, tl) } else { frame(rng) } },
        6 => Command::TrimEnd { clip, end: if rng.chance(70) { near(rng, tl) } else { frame(rng) } },
        7 => Command::SetDuration { clip, duration: rng.range(-1, 400) },
        8 | 9 => Command::SplitClip { clip, at: near(rng, tl) },
        10 => Command::SeparateAudio { clip },
        11 => Command::DeleteGap { track, frame: frame(rng) },
        12 => Command::DeleteAllGapsInTrack { track },
        13 => Command::DeleteAllGaps,
        14 => {
            if tl.tracks.len() < 6 {
                Command::AddTrack { name: None, index: if rng.chance(50) { Some(rng.below(8) as usize) } else { None } }
            } else {
                Command::RemoveTrack { track }
            }
        }
        15 => Command::MoveTrack { track, index: rng.below(8) as usize },
        16 => Command::SetTrackMuted { track, muted: rng.chance(50) },
        17 => {
            let start = if rng.chance(50) { frame(rng) } else { near(rng, tl) };
            Command::DuplicateClip { clip, track, start }
        }
        18 => {
            // Copy up to three random clips, paste them somewhere
            // (overwriting). Same clip twice yields overlapping templates.
            let all = clip_ids(tl);
            let picked: Vec<(usize, &Clip)> = (0..1 + rng.below(3))
                .filter_map(|_| rng.pick(&all))
                .filter_map(|id| Some((tl.locate(id).ok()?.0, tl.clip(id).ok()?)))
                .collect();
            let start = if rng.chance(50) { frame(rng) } else { near(rng, tl) };
            Command::PasteClips { track, start, clips: ClipTemplate::from_clips(picked) }
        }
        _ => {
            // A batch built against the current state (later commands may
            // refer to stale ids, which is fine: it must stay atomic).
            let n = rng.below(4) as usize;
            Command::Batch { commands: (0..n).map(|_| random_command(rng, tl, media, depth + 1)).collect() }
        }
    }
}

fn check_invariants(tl: &Timeline) {
    tl.validate().unwrap();
    for t in &tl.tracks {
        for c in &t.clips {
            assert!(c.start >= 0 && c.duration >= 1 && c.source_in >= 0);
            if c.kind == ClipKind::Image {
                assert_eq!(c.source_in, 0);
            }
            if c.linked_audio {
                assert_eq!(c.kind, ClipKind::Video);
            }
        }
        for g in tl.gaps(t.id).unwrap() {
            assert!(!g.is_empty());
            assert!(t.clips.iter().all(|c| c.end() <= g.start || c.start >= g.end));
        }
    }
}

fn run(seed: u64, steps: usize, rate: FrameRate) -> (usize, usize) {
    let mut rng = Rng(seed);
    let f = fx_rate(rate, 3);
    let media = vec![f.av, f.silent, f.wav, f.png];
    let mut ed = Editor::new(f.tl);
    let mut history = vec![ed.timeline().clone()];
    let (mut ok, mut err) = (0, 0);
    for step in 0..steps {
        let cmd = random_command(&mut rng, ed.timeline(), &media, 0);
        let before = ed.timeline().clone();
        let rev = ed.revision();
        match ed.apply(&cmd) {
            Ok(_) => {
                ok += 1;
                check_invariants(ed.timeline());
                if *ed.timeline() != before {
                    assert_eq!(ed.revision(), rev + 1);
                    history.push(ed.timeline().clone());
                } else {
                    assert_eq!(ed.revision(), rev);
                }
            }
            Err(e) => {
                err += 1;
                assert_eq!(*ed.timeline(), before, "seed {seed} step {step}: failed {cmd:?} ({e}) mutated state");
                assert_eq!(ed.revision(), rev);
            }
        }
        // Round-trip through the project format occasionally.
        if step % 50 == 0 {
            let back = Editor::from_json(&ed.to_json()).unwrap();
            assert_eq!(back.timeline(), ed.timeline());
        }
    }
    // Undo walks back through exactly the recorded states (history is
    // bounded at 200 steps).
    let mut expected = history.iter().rev();
    assert_eq!(Some(ed.timeline()), expected.next());
    let mut undone = 0;
    while ed.undo() {
        assert_eq!(Some(ed.timeline()), expected.next(), "seed {seed}: undo #{undone}");
        undone += 1;
    }
    assert_eq!(undone, (history.len() - 1).min(200));
    // And redo walks forward again to the final state.
    while ed.redo() {}
    assert_eq!(ed.timeline(), history.last().unwrap());
    (ok, err)
}

#[test]
fn random_commands_preserve_invariants() {
    let (mut ok, mut err) = (0, 0);
    for seed in 1..=40u64 {
        let (o, e) = run(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, 400, FrameRate::fps(30));
        ok += o;
        err += e;
    }
    // Make sure the generator exercises both paths substantially.
    assert!(ok > 3000 && err > 3000, "ok={ok} err={err}");
}

#[test]
fn random_commands_at_ntsc_rates() {
    for (i, rate) in [FrameRate::new(30000, 1001), FrameRate::new(24000, 1001), FrameRate::new(60000, 1001)]
        .into_iter()
        .enumerate()
    {
        for seed in 0..10u64 {
            run((seed + 1) * 7919 + i as u64 * 104_729, 300, rate);
        }
    }
}
