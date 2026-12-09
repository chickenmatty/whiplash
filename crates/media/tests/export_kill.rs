//! `kill_running_exports` (called when the app quits) stops ffmpeg and
//! removes the partial file. Kept in its own test binary: it is process-wide
//! and would kill exports of other tests running in parallel.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use timeline::{FrameRate, Timeline};

#[test]
fn killing_running_exports_stops_ffmpeg_and_removes_the_partial_file() {
    let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples/av_30fps.mp4");
    let mut tl = Timeline::new(FrameRate::fps(30), 1920, 1080);
    let m = tl.add_media(media::probe(&sample).unwrap());
    let t = tl.add_track(None, None);
    for i in 0..30 {
        tl.add_clip(t, m, i * 180, None).unwrap();
    }
    let dir = std::env::temp_dir().join(format!("ve-export-kill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out.mp4");

    let (tx, rx) = std::sync::mpsc::channel();
    let thread_out = out.clone();
    let worker = std::thread::spawn(move || {
        let result = media::export(&tl, &thread_out, &AtomicBool::new(false), |p| {
            let _ = tx.send(p);
        });
        result.is_err()
    });
    // Wait until the encoder is really running (the audio pass is the first 5 %), then pull the plug.
    loop {
        let p = rx.recv_timeout(Duration::from_secs(60)).expect("export reports progress");
        if p > 0.06 {
            break;
        }
    }
    assert!(dir.join(".out.mp4.partial").exists());
    let started = Instant::now();
    media::kill_running_exports();
    assert!(worker.join().unwrap(), "the export fails once ffmpeg is killed");
    assert!(started.elapsed() < Duration::from_secs(10), "stops promptly");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no output and no partial file");
    let _ = std::fs::remove_dir_all(&dir);
}
