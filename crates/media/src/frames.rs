//! [`FrameServer`](crate::FrameServer) internals.
//!
//! ## Design
//! * One shared [`State`] behind a mutex (cache + per-source request info),
//!   one condvar to wake workers. The UI thread only ever holds the lock for
//!   a hash lookup, so `video_frame` is cheap at 60 Hz.
//! * One worker thread **per video source**, spawned on first request. Each
//!   owns a streaming ffmpeg decoder (`rawvideo bgra` on stdout) for its
//!   source. Two overlapping clips from different files decode in parallel;
//!   sequential frames of one file never re-seek.
//! * Each source has a single `wanted` slot (the latest uncached request).
//!   Repeated requests for the same frame are free, and scrubbing replaces
//!   the slot so stale requests are never decoded.
//! * If the wanted frame is ahead of the decoder by at most
//!   [`STREAM_WINDOW_S`], the worker keeps reading forward (caching every
//!   frame it passes). Otherwise it kills ffmpeg and restarts at the new
//!   seek point.
//! * One extra worker decodes still images with the `image` crate.
//!
//! ## Frame accuracy
//! ffmpeg runs with `-ss <t> -i src -vf fps=R:start_time=0:round=up`. After
//! an input seek ffmpeg shifts timestamps so `t` becomes 0, and the `fps`
//! filter (with `start_time=0`) emits one frame per project frame on the
//! grid `t + j/R`. `round=up` gives "latest source frame whose timestamp is
//! <= the project frame time" semantics. Accurate seeking discards source
//! frames before `t`, so the frame *covering* `t` would be lost; therefore a
//! stream for frame `N` starts a few frames earlier (`PREROLL`, at least one
//! source frame) and the pre-roll frames are discarded. With this, frame `N`
//! decoded after a seek is bit-identical to frame `N` of a sequential decode
//! from the start (verified for 25→30, 30→29.97, 30→60, 25→24 fps).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use timeline::{Frame, FrameRate};

use crate::cache::FrameCache;
use crate::ffmpeg::{Proc, Procs, ffmpeg, read_frame};
use crate::probe::{has_image_extension, probe_av};
use crate::still::{fit_size, frame_from_bgra, load_still};
use crate::{ReadyCallback, VideoFrame};

/// Byte budget of the frame cache (~512 MB).
pub const FRAME_CACHE_BYTES: usize = 512 << 20;
/// How far ahead of the decoder a request may be and still be reached by
/// reading forward instead of re-seeking.
pub const STREAM_WINDOW_S: f64 = 2.0;
/// Read-ahead distance during playback.
pub const READ_AHEAD_S: f64 = 0.5;
/// Read-ahead only applies to sources requested this recently (sources that
/// scrolled out of view stop decoding).
const READ_AHEAD_RECENCY: Duration = Duration::from_millis(500);
/// An idle source closes its ffmpeg process after this long.
const IDLE_CLOSE: Duration = Duration::from_secs(10);
/// Cache index used for still images.
const IMAGE_INDEX: i64 = i64::MIN;
/// Seek slightly after the exact grid time so source frames that sit
/// exactly on a project frame boundary survive rounding (see module docs).
const SEEK_NUDGE_S: f64 = 0.0001;

pub struct Server {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

struct Shared {
    rate: FrameRate,
    max_w: u32,
    max_h: u32,
    on_ready: ReadyCallback,
    state: Mutex<State>,
    wake: Condvar,
    procs: Arc<Procs>,
}

struct State {
    cache: FrameCache,
    sources: HashMap<PathBuf, Source>,
    image_queue: VecDeque<PathBuf>,
    image_pending: HashSet<PathBuf>,
    image_failed: HashSet<PathBuf>,
    playing: bool,
    shutdown: bool,
}

struct Source {
    /// Latest requested frame that is not cached yet.
    wanted: Option<Frame>,
    /// Low-priority warm-up request (an upcoming clip's first frame).
    prefetch: Option<Frame>,
    last_requested: Frame,
    requested_at: Instant,
    /// Upper bound for valid frames (from the probed duration, refined to
    /// the exact last frame when the decoder hits end of stream).
    last_frame: Option<Frame>,
    failed: bool,
}

/// Per-source decoder settings, from a one-time probe.
struct Setup {
    width: u32,
    height: u32,
    decoder: Option<&'static str>,
    /// HDR sources are tone mapped to SDR after scaling.
    hdr: Option<crate::hdr::Hdr>,
    /// Project frames that cover at least one source frame (+1 margin).
    preroll: Frame,
}

/// A running ffmpeg stream that outputs project frames `start, start+1, …`.
struct Decoder {
    proc: Proc,
    start: Frame,
    /// Index of the next frame on stdout.
    next: Frame,
    /// Frames before this index are pre-roll and are discarded.
    first_valid: Frame,
    produced: i64,
}

impl Server {
    pub fn new(rate: FrameRate, max_w: u32, max_h: u32, on_ready: ReadyCallback) -> Self {
        let shared = Arc::new(Shared {
            rate,
            max_w: max_w.max(1),
            max_h: max_h.max(1),
            on_ready,
            state: Mutex::new(State {
                cache: FrameCache::new(FRAME_CACHE_BYTES),
                sources: HashMap::new(),
                image_queue: VecDeque::new(),
                image_pending: HashSet::new(),
                image_failed: HashSet::new(),
                playing: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
            procs: Arc::default(),
        });
        let image_worker = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("media-images".into())
                .spawn(move || shared.image_worker())
                .expect("spawn image worker")
        };
        Self { shared, threads: Mutex::new(vec![image_worker]) }
    }

    /// Registers `path` and spawns its worker on first use.
    fn ensure_source(&self, st: &mut State, path: &Path) {
        if st.sources.contains_key(path) {
            return;
        }
        st.sources.insert(
            path.to_path_buf(),
            Source {
                wanted: None,
                prefetch: None,
                last_requested: 0,
                // Not "recently requested": no read-ahead until a real request.
                requested_at: Instant::now().checked_sub(READ_AHEAD_RECENCY).unwrap_or_else(Instant::now),
                last_frame: None,
                failed: false,
            },
        );
        let shared = self.shared.clone();
        let owned = path.to_path_buf();
        if let Ok(handle) = std::thread::Builder::new()
            .name("media-video".into())
            .spawn(move || shared.source_worker(owned))
        {
            self.threads.lock().unwrap().push(handle);
        }
    }

    pub fn video_frame(&self, path: &Path, frame: Frame) -> Option<Arc<VideoFrame>> {
        if has_image_extension(path) {
            return self.image(path);
        }
        let mut guard = self.shared.lock();
        if guard.shutdown {
            return None;
        }
        self.ensure_source(&mut guard, path);
        let st = &mut *guard;
        let src = st.sources.get_mut(path).expect("inserted above");
        let mut frame = frame.max(0);
        if let Some(last) = src.last_frame {
            frame = frame.min(last);
        }
        src.last_requested = frame;
        src.requested_at = Instant::now();
        if let Some(hit) = st.cache.get(&(path.to_path_buf(), frame)) {
            src.wanted = None;
            if st.playing {
                self.shared.wake.notify_all(); // let the worker read ahead
            }
            return Some(hit);
        }
        if src.failed {
            return None;
        }
        if src.prefetch == Some(frame) {
            src.prefetch = None;
        }
        if src.wanted != Some(frame) {
            src.wanted = Some(frame);
            self.shared.wake.notify_all();
        }
        st.cache.nearest(path, frame)
    }

    pub fn prefetch(&self, path: &Path, frame: Frame) {
        if has_image_extension(path) {
            self.image(path);
            return;
        }
        let mut guard = self.shared.lock();
        if guard.shutdown {
            return;
        }
        self.ensure_source(&mut guard, path);
        let st = &mut *guard;
        let src = st.sources.get_mut(path).expect("inserted above");
        let mut frame = frame.max(0);
        if let Some(last) = src.last_frame {
            frame = frame.min(last);
        }
        if src.failed || st.cache.contains(&(path.to_path_buf(), frame)) {
            return;
        }
        if src.prefetch != Some(frame) {
            src.prefetch = Some(frame);
            self.shared.wake.notify_all();
        }
    }

    pub fn cached_video_frame(&self, path: &Path, frame: Frame) -> Option<Arc<VideoFrame>> {
        let mut st = self.shared.lock();
        let mut frame = frame.max(0);
        if let Some(last) = st.sources.get(path).and_then(|s| s.last_frame) {
            frame = frame.min(last);
        }
        st.cache.get(&(path.to_path_buf(), frame))
    }

    pub fn image(&self, path: &Path) -> Option<Arc<VideoFrame>> {
        let mut st = self.shared.lock();
        if let Some(hit) = st.cache.get(&(path.to_path_buf(), IMAGE_INDEX)) {
            return Some(hit);
        }
        if !st.shutdown && !st.image_failed.contains(path) && st.image_pending.insert(path.into()) {
            st.image_queue.push_back(path.to_path_buf());
            self.shared.wake.notify_all();
        }
        None
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.lock().playing = playing;
        self.shared.wake.notify_all();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        // Killing the children unblocks workers reading their stdout.
        self.shared.procs.kill_all();
        self.shared.wake.notify_all();
        for t in self.threads.lock().unwrap().drain(..) {
            let _ = t.join();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn image_worker(&self) {
        loop {
            let path = {
                let mut st = self.lock();
                loop {
                    if st.shutdown {
                        return;
                    }
                    if let Some(p) = st.image_queue.pop_front() {
                        break p;
                    }
                    st = self.wake.wait(st).unwrap();
                }
            };
            let result = load_still(&path, self.max_w, self.max_h);
            let mut st = self.lock();
            st.image_pending.remove(&path);
            match result {
                Ok(frame) => st.cache.insert((path, IMAGE_INDEX), Arc::new(frame)),
                Err(_) => {
                    st.image_failed.insert(path);
                }
            }
            drop(st);
            (self.on_ready)();
        }
    }

    /// Blocks until there is something to decode for `path` and returns the
    /// target frame; `None` means shut down. Calls `on_ready` if a pending
    /// request turns out to be satisfied already, and closes an idle
    /// decoder after [`IDLE_CLOSE`].
    fn next_target(&self, path: &Path, dec: &mut Option<Decoder>) -> Option<Frame> {
        let idle_since = Instant::now();
        let mut st = self.lock();
        loop {
            if st.shutdown {
                return None;
            }
            let (target, satisfied) = self.pick_target(&mut st, path);
            if satisfied {
                drop(st);
                (self.on_ready)();
                st = self.lock();
                continue;
            }
            if target.is_some() {
                return target;
            }
            if dec.is_some() && idle_since.elapsed() > IDLE_CLOSE {
                drop(st);
                *dec = None; // kills ffmpeg; not done under the lock
                st = self.lock();
                continue;
            }
            st = self.wake.wait_timeout(st, Duration::from_secs(1)).unwrap().0;
        }
    }

    fn pick_target(&self, st: &mut State, path: &Path) -> (Option<Frame>, bool) {
        let src = st.sources.get_mut(path).expect("source registered before worker");
        if src.failed {
            return (None, false);
        }
        if let Some(mut w) = src.wanted {
            if let Some(last) = src.last_frame {
                w = w.min(last);
            }
            if !st.cache.contains(&(path.to_path_buf(), w)) {
                src.wanted = Some(w);
                return (Some(w), false);
            }
            src.wanted = None;
            return (None, true);
        }
        let active = st.playing && src.requested_at.elapsed() < READ_AHEAD_RECENCY;
        if active {
            let mut end = src.last_requested + (READ_AHEAD_S * self.rate.as_f64()).ceil() as Frame;
            if let Some(last) = src.last_frame {
                end = end.min(last);
            }
            let next = (src.last_requested + 1..=end)
                .find(|f| !st.cache.contains(&(path.to_path_buf(), *f)));
            if next.is_some() {
                return (next, false);
            }
        }
        if let Some(mut p) = src.prefetch {
            if let Some(last) = src.last_frame {
                p = p.min(last);
            }
            if st.cache.contains(&(path.to_path_buf(), p)) {
                src.prefetch = None;
                return (None, false);
            }
            // A source that is being played keeps its decoder where playback
            // is; only warm up frames the stream reaches by reading forward.
            let window = (STREAM_WINDOW_S * self.rate.as_f64()).ceil() as Frame;
            if !active || (p > src.last_requested && p - src.last_requested <= window) {
                src.prefetch = Some(p);
                return (Some(p), false);
            }
        }
        (None, false)
    }

    fn mark_failed(&self, path: &Path) {
        if let Some(src) = self.lock().sources.get_mut(path) {
            src.failed = true;
            src.wanted = None;
        }
        (self.on_ready)();
    }

    fn setup(&self, path: &Path) -> anyhow::Result<Setup> {
        let (info, details) = probe_av(path)?;
        anyhow::ensure!(info.has_video, "{} has no video stream", path.display());
        let (width, height) = fit_size(info.width, info.height, self.max_w, self.max_h);
        let rate = self.rate.as_f64();
        let preroll = match info.source_fps {
            Some(fps) if fps > 0.0 => (rate / fps).ceil() as Frame + 1,
            _ => (rate * 0.5).ceil() as Frame,
        };
        if let Some(d) = info.duration_seconds {
            let est_last = self.rate.whole_frames_in(d) - 1;
            if let Some(src) = self.lock().sources.get_mut(path) {
                src.last_frame = Some(est_last.max(0));
            }
        }
        Ok(Setup { width, height, decoder: details.decoder, hdr: details.hdr, preroll })
    }

    fn start_decoder(&self, path: &Path, setup: &Setup, start: Frame, first_valid: Frame) -> std::io::Result<Decoder> {
        let mut cmd = ffmpeg();
        if let Some(dec) = setup.decoder {
            cmd.args(["-c:v", dec]);
        }
        if start > 0 {
            let t = self.rate.frame_to_seconds(start) + SEEK_NUDGE_S;
            cmd.arg("-ss").arg(format!("{t:.6}"));
        }
        let mut vf = format!(
            "fps={}/{}:start_time=0:round=up,scale={}:{}:flags=bilinear",
            self.rate.num, self.rate.den, setup.width, setup.height
        );
        if let Some(hdr) = setup.hdr {
            vf.push(',');
            vf.push_str(hdr.tonemap_filter());
        }
        cmd.arg("-i").arg(path);
        cmd.args(["-an", "-sn", "-dn", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
        Ok(Decoder { proc: self.procs.spawn(cmd)?, start, next: start, first_valid, produced: 0 })
    }

    fn source_worker(&self, path: PathBuf) {
        let window = (STREAM_WINDOW_S * self.rate.as_f64()).ceil() as Frame;
        let mut dec: Option<Decoder> = None;
        let mut setup: Option<Setup> = None;
        // How far to jump back when a seek lands past the end of the stream.
        let mut rewind = window;
        let mut rewind_to: Option<Frame> = None;

        while let Some(target) = self.next_target(&path, &mut dec) {
            if setup.is_none() {
                match self.setup(&path) {
                    Ok(s) => setup = Some(s),
                    Err(_) => {
                        self.mark_failed(&path);
                        continue;
                    }
                }
                continue; // re-pick: the probe may have clamped the target
            }
            let s = setup.as_ref().expect("set above");

            let reachable = dec
                .as_ref()
                .is_some_and(|d| d.next <= target && target - d.next <= window);
            if !reachable {
                dec = None;
                let preroll_start = (target - s.preroll).max(0);
                let start = rewind_to.take().map_or(preroll_start, |r| r.min(preroll_start));
                let first_valid = if start > 0 { start + s.preroll } else { 0 };
                match self.start_decoder(&path, s, start, first_valid) {
                    Ok(d) => dec = Some(d),
                    Err(_) => {
                        self.mark_failed(&path);
                        continue;
                    }
                }
            }

            let d = dec.as_mut().expect("decoder running");
            let frame_bytes = s.width as usize * s.height as usize * 4;
            let mut ended = false;
            loop {
                let mut buf = vec![0u8; frame_bytes];
                if !matches!(read_frame(&mut d.proc.stdout, &mut buf), Ok(true)) {
                    ended = true;
                    break;
                }
                let n = d.next;
                d.next += 1;
                d.produced += 1;
                if n < d.first_valid {
                    continue;
                }
                let frame = Arc::new(frame_from_bgra(s.width, s.height, buf));
                let mut st = self.lock();
                if st.shutdown {
                    return;
                }
                st.cache.insert((path.clone(), n), frame);
                let src = st.sources.get_mut(&path).expect("registered");
                let hit = src.wanted == Some(n);
                if hit {
                    src.wanted = None;
                }
                if src.prefetch == Some(n) {
                    src.prefetch = None;
                }
                // Stop early if the user scrubbed somewhere this stream
                // won't reach soon; the outer loop will re-seek.
                let redirected = src.wanted.is_some_and(|w| w < d.next || w - d.next > window);
                drop(st);
                if hit {
                    (self.on_ready)();
                }
                if n >= target || redirected {
                    break;
                }
            }
            if !ended {
                rewind = window;
                continue;
            }

            // End of stream: learn where the source really ends.
            let (start, next, produced) = (d.start, d.next, d.produced);
            dec = None;
            let mut st = self.lock();
            let src = st.sources.get_mut(&path).expect("registered");
            let bound = if produced > 0 {
                rewind = window;
                next - 1
            } else if start > 0 {
                // The seek landed past the end; retry from further back.
                rewind_to = Some((start - rewind).max(0));
                rewind = rewind.saturating_mul(2);
                start - 1
            } else {
                drop(st);
                self.mark_failed(&path);
                continue;
            };
            src.last_frame = Some(src.last_frame.map_or(bound, |l| l.min(bound)));
            if let Some(w) = src.wanted {
                src.wanted = Some(w.min(bound));
            }
            if let Some(p) = src.prefetch {
                src.prefetch = Some(p.min(bound));
            }
            // pick_target re-clamps `wanted`; if the last frame is cached
            // it clears the request and calls `on_ready`.
        }
    }
}
