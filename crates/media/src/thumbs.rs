//! [`Thumbnailer`](crate::Thumbnailer) internals: filmstrip thumbnails and
//! waveform peaks.
//!
//! A small pool of workers ([`THUMB_WORKERS`]) takes jobs from a shared
//! queue. Thumbnail jobs run newest-first (the user is looking at what they
//! asked for last) and the queue is bounded, so fast scrolling does not
//! build up a backlog. Each `(path, quantized time)` is requested at most
//! once: pending and failed keys are remembered.
//!
//! Waveforms decode the audio once to mono f32 at [`WAVEFORM_RATE`] Hz. A
//! coarse peak level (one value per [`BASE_BUCKET`] samples) is precomputed
//! so any bucket size at or above it is derived quickly on the calling
//! thread; finer bucket sizes scan the PCM directly. Results are cached per
//! `(path, seconds_per_bucket)`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crate::cache::FrameCache;
use crate::ffmpeg::{Procs, f32le_to_vec, ffmpeg};
use crate::probe::{has_image_extension, is_image};
use crate::still::{frame_from_bgra, load_still};
use crate::{ReadyCallback, VideoFrame};

/// Thumbnails are cached at multiples of this many seconds.
pub const THUMB_QUANTUM_S: f64 = 0.5;
/// Number of thumbnail/waveform worker threads.
pub const THUMB_WORKERS: usize = 3;
/// Sample rate of the PCM used for waveforms.
pub const WAVEFORM_RATE: u32 = 8000;
const BASE_BUCKET: usize = 64;
const THUMB_CACHE_BYTES: usize = 96 << 20;
const MAX_QUEUED_THUMBS: usize = 256;
const MAX_PEAK_ENTRIES: usize = 256;

pub struct Thumbs {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

struct Shared {
    height: u32,
    on_ready: ReadyCallback,
    state: Mutex<State>,
    wake: Condvar,
    procs: Arc<Procs>,
}

type ThumbKey = (PathBuf, i64);

struct State {
    thumbs: FrameCache,
    thumb_pending: HashSet<ThumbKey>,
    thumb_failed: HashSet<ThumbKey>,
    /// Newest request at the back.
    thumb_queue: VecDeque<ThumbKey>,
    pcm: HashMap<PathBuf, Pcm>,
    pcm_queue: VecDeque<PathBuf>,
    peaks: HashMap<(PathBuf, u64), Arc<Vec<f32>>>,
    shutdown: bool,
}

enum Pcm {
    Pending,
    Failed,
    Ready(Arc<Waveform>),
}

struct Waveform {
    samples: Vec<f32>,
    /// Peak of each `BASE_BUCKET`-sample block.
    base: Vec<f32>,
}

enum Job {
    Thumb(ThumbKey),
    Pcm(PathBuf),
}

impl Thumbs {
    pub fn new(height: u32, on_ready: ReadyCallback) -> Self {
        let shared = Arc::new(Shared {
            height: height.max(1),
            on_ready,
            state: Mutex::new(State {
                thumbs: FrameCache::new(THUMB_CACHE_BYTES),
                thumb_pending: HashSet::new(),
                thumb_failed: HashSet::new(),
                thumb_queue: VecDeque::new(),
                pcm: HashMap::new(),
                pcm_queue: VecDeque::new(),
                peaks: HashMap::new(),
                shutdown: false,
            }),
            wake: Condvar::new(),
            procs: Arc::default(),
        });
        let threads = (0..THUMB_WORKERS)
            .filter_map(|_| {
                let shared = shared.clone();
                std::thread::Builder::new()
                    .name("media-thumbs".into())
                    .spawn(move || shared.worker())
                    .ok()
            })
            .collect();
        Self { shared, threads }
    }

    pub fn thumbnail(&self, path: &Path, seconds: f64) -> Option<Arc<VideoFrame>> {
        let q = (seconds.max(0.0) / THUMB_QUANTUM_S).round() * THUMB_QUANTUM_S;
        self.thumbnail_exact(path, q)
    }

    /// Like [`thumbnail`](Self::thumbnail) but without quantization: the
    /// thumbnail shows the source frame at `seconds` (millisecond-keyed
    /// cache). Used by the timeline at frame-level zoom, where every frame
    /// cell must show its own picture.
    pub fn thumbnail_exact(&self, path: &Path, seconds: f64) -> Option<Arc<VideoFrame>> {
        // Cache index is in milliseconds. Images look the same at every
        // time, so they share index 0.
        let index = if has_image_extension(path) || !seconds.is_finite() {
            0
        } else {
            // Floor: ffmpeg returns the first frame with pts >= t, so t must not
            // round past the wanted frame's timestamp.
            (seconds.max(0.0) * 1000.0 + 1e-6).floor() as i64
        };
        let key = (path.to_path_buf(), index);
        let mut st = self.shared.lock();
        if let Some(hit) = st.thumbs.get(&key) {
            return Some(hit);
        }
        if st.shutdown || st.thumb_failed.contains(&key) || st.thumb_pending.contains(&key) {
            return st.thumbs.nearest(path, index);
        }
        st.thumb_pending.insert(key.clone());
        st.thumb_queue.push_back(key);
        if st.thumb_queue.len() > MAX_QUEUED_THUMBS
            && let Some(old) = st.thumb_queue.pop_front()
        {
            st.thumb_pending.remove(&old);
        }
        self.shared.wake.notify_one();
        st.thumbs.nearest(path, index)
    }

    pub fn waveform(&self, path: &Path, seconds_per_bucket: f64) -> Option<Arc<Vec<f32>>> {
        if !(seconds_per_bucket.is_finite() && seconds_per_bucket > 0.0) {
            return None;
        }
        let mut st = self.shared.lock();
        let wf = match st.pcm.get(path) {
            Some(Pcm::Ready(wf)) => wf.clone(),
            Some(Pcm::Pending | Pcm::Failed) => return None,
            None => {
                st.pcm.insert(path.to_path_buf(), Pcm::Pending);
                st.pcm_queue.push_back(path.to_path_buf());
                self.shared.wake.notify_one();
                return None;
            }
        };
        let key = (path.to_path_buf(), seconds_per_bucket.to_bits());
        if let Some(p) = st.peaks.get(&key) {
            return Some(p.clone());
        }
        drop(st); // compute without blocking other callers
        let peaks = Arc::new(wf.peaks(seconds_per_bucket));
        let mut st = self.shared.lock();
        if st.peaks.len() >= MAX_PEAK_ENTRIES {
            st.peaks.clear();
        }
        st.peaks.insert(key, peaks.clone());
        Some(peaks)
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.procs.kill_all();
        self.shared.wake.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn worker(&self) {
        loop {
            let job = {
                let mut st = self.lock();
                loop {
                    if st.shutdown {
                        return;
                    }
                    // Waveforms first: there is one per source and the
                    // timeline shows them immediately.
                    if let Some(p) = st.pcm_queue.pop_front() {
                        break Job::Pcm(p);
                    }
                    if let Some(k) = st.thumb_queue.pop_back() {
                        break Job::Thumb(k);
                    }
                    st = self.wake.wait(st).unwrap();
                }
            };
            match job {
                Job::Thumb(key) => {
                    let result = self.make_thumb(&key.0, key.1 as f64 / 1000.0);
                    let mut st = self.lock();
                    st.thumb_pending.remove(&key);
                    match result {
                        Some(frame) => st.thumbs.insert(key, Arc::new(frame)),
                        None => {
                            st.thumb_failed.insert(key);
                        }
                    }
                }
                Job::Pcm(path) => {
                    let result = self.decode_pcm(&path);
                    let entry = match result {
                        Some(samples) => Pcm::Ready(Arc::new(Waveform::new(samples))),
                        None => Pcm::Failed,
                    };
                    self.lock().pcm.insert(path, entry);
                }
            }
            (self.on_ready)();
        }
    }

    fn make_thumb(&self, path: &Path, seconds: f64) -> Option<VideoFrame> {
        if is_image(path) {
            return load_still(path, u32::MAX, self.height).ok();
        }
        // A time at/after the end yields no frame; step back and retry.
        let mut t = seconds;
        let mut vf = format!("scale=-2:{}:flags=bilinear", self.height);
        if let Some(hdr) = crate::hdr::detect(path) {
            vf.push(',');
            vf.push_str(hdr.tonemap_filter());
        }
        for _ in 0..4 {
            let mut cmd = ffmpeg();
            if t > 0.0 {
                cmd.arg("-ss").arg(format!("{t:.3}"));
            }
            cmd.arg("-i").arg(path).args([
                "-an",
                "-sn",
                "-dn",
                "-frames:v",
                "1",
                "-vf",
                &vf,
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "-",
            ]);
            let bytes = self.procs.run(cmd).ok()?;
            let row = self.height as usize * 4;
            if !bytes.is_empty() && bytes.len() % row == 0 {
                let width = (bytes.len() / row) as u32;
                return Some(frame_from_bgra(width, self.height, bytes));
            }
            if t <= 0.0 {
                return None;
            }
            t = (t - 1.0).max(0.0);
        }
        None
    }

    fn decode_pcm(&self, path: &Path) -> Option<Vec<f32>> {
        let mut cmd = ffmpeg();
        cmd.arg("-i").arg(path).args(["-vn", "-sn", "-dn", "-ac", "1", "-ar"]);
        cmd.arg(WAVEFORM_RATE.to_string()).args(["-f", "f32le", "-"]);
        let bytes = self.procs.run(cmd).ok()?;
        Some(f32le_to_vec(&bytes))
    }
}

impl Waveform {
    fn new(samples: Vec<f32>) -> Self {
        let base = samples.chunks(BASE_BUCKET).map(peak).collect();
        Self { samples, base }
    }

    /// Peak per bucket of `spb` seconds, covering the whole source.
    fn peaks(&self, spb: f64) -> Vec<f32> {
        let len = self.samples.len();
        if len == 0 {
            return Vec::new();
        }
        let bucket = spb * WAVEFORM_RATE as f64; // samples per bucket
        let count = (len as f64 / bucket).ceil().max(1.0) as usize;
        let (data, unit): (&[f32], f64) = if bucket >= BASE_BUCKET as f64 {
            (&self.base, bucket / BASE_BUCKET as f64)
        } else {
            (&self.samples, bucket)
        };
        (0..count)
            .map(|i| {
                let lo = ((i as f64 * unit).floor() as usize).min(data.len() - 1);
                let hi = (((i + 1) as f64 * unit).ceil() as usize).clamp(lo + 1, data.len());
                peak(&data[lo..hi])
            })
            .collect()
    }
}

fn peak(s: &[f32]) -> f32 {
    s.iter().fold(0.0f32, |m, v| m.max(v.abs())).min(1.0)
}
