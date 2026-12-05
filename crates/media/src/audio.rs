//! [`AudioEngine`](crate::AudioEngine) internals.
//!
//! ## Design
//! * cpal's `Stream` is `!Send` on macOS, so a dedicated thread creates the
//!   stream, owns it, and parks until the engine is dropped. The engine
//!   itself only holds an `Arc<Shared>`, so every method is callable from
//!   the GPUI main thread and none of them block on I/O.
//! * Sources are decoded by ffmpeg straight to interleaved f32 at the
//!   device's sample rate and channel count (ffmpeg resamples/remixes), one
//!   thread per source, cached by path for the engine's lifetime.
//! * `play` converts every segment to integer sample-frame bounds relative
//!   to the play start once. The callback then only adds slices of the
//!   cached PCM: sample-exact, no drift, no allocation.
//! * The mix lives in a `Mutex` that the callback only `try_lock`s. On
//!   contention (a `play`/`stop` or a source finishing decoding at that
//!   exact moment) it outputs one buffer of silence and does not advance
//!   the clock, so audio and the clock stay in agreement.
//! * The playback clock is the number of sample frames rendered since
//!   `play`. Between callbacks it is interpolated with the wall clock
//!   (capped at what has been rendered) and made monotonic, so it is smooth
//!   enough to drive 60 Hz video.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::ffmpeg::{Procs, f32le_to_vec, ffmpeg};
use crate::{AudioSegment, ReadyCallback};

pub struct Engine {
    shared: Arc<Shared>,
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    rate: u32,
    channels: u16,
    on_ready: ReadyCallback,
    mix: Mutex<Mix>,
    pcm: Mutex<HashMap<PathBuf, Pcm>>,
    procs: Arc<Procs>,
}

#[derive(Clone)]
enum Pcm {
    Pending,
    Failed,
    Ready(Arc<Vec<f32>>),
}

#[derive(Default)]
struct Mix {
    playing: bool,
    from_s: f64,
    segments: Vec<Active>,
    /// Sample frames rendered since `play`.
    rendered: u64,
    /// Start frame of the last rendered buffer and when it was rendered.
    clock: Option<(u64, Instant)>,
    /// Last value returned by `position_s` (monotonic guard).
    last_pos: f64,
}

/// A segment in sample frames relative to the play start (`g` = frames
/// since `play`): active for `start <= g < end`, reading source frame
/// `g + offset`.
struct Active {
    path: PathBuf,
    gain: f32,
    start: i64,
    end: i64,
    offset: i64,
    pcm: Option<Arc<Vec<f32>>>,
}

impl Engine {
    pub fn new(on_ready: ReadyCallback) -> anyhow::Result<Self> {
        let (result_tx, result_rx) = mpsc::channel::<anyhow::Result<Arc<Shared>>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("media-audio".into())
            .spawn(move || match open_stream(on_ready) {
                Ok((stream, shared)) => {
                    let _ = result_tx.send(Ok(shared));
                    let _ = stop_rx.recv(); // returns when the engine drops
                    drop(stream);
                }
                Err(e) => {
                    let _ = result_tx.send(Err(e));
                }
            })?;
        let shared = result_rx.recv().context("audio thread exited")??;
        Ok(Self { shared, stop_tx: Some(stop_tx), thread: Some(thread) })
    }

    pub fn play(&self, segments: Vec<AudioSegment>, from_s: f64) {
        let rate = self.shared.rate as f64;
        let frames = |s: f64| (s * rate).round() as i64;
        let active: Vec<Active> = segments
            .into_iter()
            .filter(|s| s.duration_s > 0.0)
            .map(|s| Active {
                pcm: self.shared.pcm_for(&s.path),
                gain: s.gain,
                start: frames(s.timeline_start_s - from_s),
                end: frames(s.timeline_start_s + s.duration_s - from_s),
                offset: frames(s.source_in_s - s.timeline_start_s + from_s),
                path: s.path,
            })
            .collect();
        let old = {
            let mut mix = self.shared.mix.lock().unwrap();
            mix.playing = true;
            mix.from_s = from_s;
            mix.rendered = 0;
            mix.clock = None;
            mix.last_pos = from_s;
            std::mem::replace(&mut mix.segments, active)
        };
        drop(old); // freed here, never in the audio callback
    }

    pub fn stop(&self) {
        let old = {
            let mut mix = self.shared.mix.lock().unwrap();
            mix.playing = false;
            mix.clock = None;
            std::mem::take(&mut mix.segments)
        };
        drop(old);
    }

    pub fn position_s(&self) -> Option<f64> {
        let mut mix = self.shared.mix.lock().unwrap();
        if !mix.playing {
            return None;
        }
        let rate = self.shared.rate as f64;
        let frames = match mix.clock {
            None => 0.0,
            Some((start, at)) => {
                (start as f64 + at.elapsed().as_secs_f64() * rate).min(mix.rendered as f64)
            }
        };
        let pos = (mix.from_s + frames / rate).max(mix.last_pos);
        mix.last_pos = pos;
        Some(pos)
    }

    pub fn preload(&self, path: &Path) {
        self.shared.pcm_for(path);
    }

    /// Output sample rate of the device.
    pub fn sample_rate(&self) -> u32 {
        self.shared.rate
    }

    /// Output channel count of the device.
    pub fn channels(&self) -> u16 {
        self.shared.channels
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.procs.kill_all();
        drop(self.stop_tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn open_stream(on_ready: ReadyCallback) -> anyhow::Result<(cpal::Stream, Arc<Shared>)> {
    let host = cpal::default_host();
    let device = host.default_output_device().context("no audio output device")?;
    let supported = device
        .default_output_config()
        .map_err(|e| anyhow!("no output config: {e}"))?;
    let config = cpal::StreamConfig {
        channels: supported.channels(),
        sample_rate: supported.sample_rate(),
        buffer_size: cpal::BufferSize::Default,
    };
    let shared = Arc::new(Shared {
        rate: config.sample_rate,
        channels: config.channels.max(1),
        on_ready,
        mix: Mutex::new(Mix::default()),
        pcm: Mutex::new(HashMap::new()),
        procs: Arc::default(),
    });
    let render = shared.clone();
    let stream = device
        .build_output_stream::<f32, _, _>(
            config,
            move |data, _| render.render(data),
            |e| eprintln!("audio stream error: {e}"),
            None,
        )
        .map_err(|e| anyhow!("cannot open audio stream: {e}"))?;
    stream.play().map_err(|e| anyhow!("cannot start audio stream: {e}"))?;
    Ok((stream, shared))
}

impl Shared {
    /// Audio callback: mixes the active segments into `out`.
    fn render(&self, out: &mut [f32]) {
        out.fill(0.0);
        let Ok(mut mix) = self.mix.try_lock() else { return };
        if !mix.playing {
            return;
        }
        let ch = self.channels as usize;
        let n = (out.len() / ch) as i64;
        let g0 = mix.rendered as i64;
        for seg in &mix.segments {
            let Some(pcm) = &seg.pcm else { continue };
            let k0 = (seg.start - g0).clamp(0, n);
            let k1 = (seg.end - g0).clamp(0, n);
            for k in k0..k1 {
                let src = g0 + k + seg.offset;
                if src < 0 {
                    continue;
                }
                let i = src as usize * ch;
                let Some(frame) = pcm.get(i..i + ch) else { break };
                let o = k as usize * ch;
                for (d, s) in out[o..o + ch].iter_mut().zip(frame) {
                    *d += s * seg.gain;
                }
            }
        }
        for s in out.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
        mix.clock = Some((mix.rendered, Instant::now()));
        mix.rendered += n as u64;
    }

    /// Returns the decoded PCM of `path`, starting a background decode on
    /// first use.
    fn pcm_for(self: &Arc<Self>, path: &Path) -> Option<Arc<Vec<f32>>> {
        let mut cache = self.pcm.lock().unwrap();
        match cache.get(path) {
            Some(Pcm::Ready(p)) => return Some(p.clone()),
            Some(Pcm::Pending | Pcm::Failed) => return None,
            None => {}
        }
        cache.insert(path.to_path_buf(), Pcm::Pending);
        let shared = self.clone();
        let owned = path.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("media-audio-decode".into())
            .spawn(move || shared.decode(owned));
        if spawned.is_err() {
            // Leave it retryable rather than stuck in Pending.
            cache.remove(path);
        }
        None
    }

    fn decode(&self, path: PathBuf) {
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(&path).args(["-vn", "-sn", "-dn", "-ac"]);
        cmd.arg(self.channels.to_string()).arg("-ar").arg(self.rate.to_string());
        cmd.args(["-f", "f32le", "-"]);
        let entry = match self.procs.run(cmd) {
            Ok(bytes) => Pcm::Ready(Arc::new(f32le_to_vec(&bytes))),
            Err(_) => Pcm::Failed,
        };
        self.pcm.lock().unwrap().insert(path.clone(), entry.clone());
        if let Pcm::Ready(pcm) = entry {
            // Join the running mix; the sample counter keeps it in sync.
            let mut mix = self.mix.lock().unwrap();
            for seg in mix.segments.iter_mut().filter(|s| s.path == path && s.pcm.is_none()) {
                seg.pcm = Some(pcm.clone());
            }
            drop(mix);
            (self.on_ready)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(channels: u16) -> Arc<Shared> {
        Arc::new(Shared {
            rate: 10,
            channels,
            on_ready: Arc::new(|| {}),
            mix: Mutex::new(Mix::default()),
            pcm: Mutex::new(HashMap::new()),
            procs: Arc::default(),
        })
    }

    fn seg(start: i64, end: i64, offset: i64, gain: f32, pcm: Option<Arc<Vec<f32>>>) -> Active {
        Active { path: "a".into(), gain, start, end, offset, pcm }
    }

    fn approx(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
    }

    #[test]
    fn mixes_segments_sample_exactly() {
        let s = shared(1);
        // Source sample i has value i/100.
        let pcm: Arc<Vec<f32>> = Arc::new((0..100).map(|i| i as f32 / 100.0).collect());
        {
            let mut mix = s.mix.lock().unwrap();
            mix.playing = true;
            // Active for frames 2..5 reading source frame g+8, plus a
            // segment whose PCM is still decoding (silent for now).
            mix.segments = vec![seg(2, 5, 8, 1.0, Some(pcm.clone())), seg(0, 8, 0, 1.0, None)];
        }
        let mut out = [9.0f32; 4];
        s.render(&mut out);
        assert!(approx(&out, &[0.0, 0.0, 0.10, 0.11]), "{out:?}");
        // The PCM arrives mid-play: the segment joins in sync at frame 4.
        s.mix.lock().unwrap().segments[1].pcm = Some(pcm);
        s.render(&mut out);
        assert!(approx(&out, &[0.12 + 0.04, 0.05, 0.06, 0.07]), "{out:?}");
        assert_eq!(s.mix.lock().unwrap().rendered, 8);
    }

    #[test]
    fn clamps_gain_and_stops_at_source_end() {
        let s = shared(2);
        let pcm = Arc::new(vec![0.8f32; 20]); // 10 stereo frames
        {
            let mut mix = s.mix.lock().unwrap();
            mix.playing = true;
            mix.segments = vec![seg(0, 100, 0, 1.0, Some(pcm.clone())), seg(0, 100, 0, 0.5, Some(pcm))];
        }
        let mut out = [0.0f32; 4];
        s.render(&mut out);
        assert_eq!(out, [1.0; 4]);
        let mut long = [0.0f32; 40];
        s.render(&mut long); // frames 2..22; source ends at frame 10
        assert!(long[..16].iter().all(|v| *v == 1.0));
        assert!(long[16..].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn stopped_engine_is_silent() {
        let s = shared(1);
        s.mix.lock().unwrap().segments = vec![seg(0, 10, 0, 1.0, Some(Arc::new(vec![0.5; 10])))];
        let mut out = [1.0f32; 4];
        s.render(&mut out);
        assert_eq!(out, [0.0; 4]);
    }
}
