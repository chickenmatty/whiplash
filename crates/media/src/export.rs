//! Export: renders the whole timeline to one video file.
//!
//! ## Pipeline
//!
//! ffmpeg opens every input of a filter graph at once, and each decoder
//! needs several threads, so one graph for a timeline with hundreds of clips
//! runs out of threads and file handles. The export therefore renders the
//! timeline in **windows** of a bounded number of clips:
//!
//! 1. **Audio pass** (only if some clip has sound). Each audio window is
//!    mixed by its own ffmpeg to 48 kHz stereo `f32le` and appended to a
//!    temporary file. Windows are sample-exact: boundaries are rounded
//!    cumulatively, so they tile the timeline with no gap or overlap.
//! 2. **Video pass.** Each video window is rendered by its own ffmpeg to raw
//!    `yuv420p` frames on a pipe. A single *encoder* ffmpeg reads the frames
//!    of all windows, one after the other, from its stdin (plus the temporary
//!    audio file) and writes the final container. The next window's renderer
//!    is started while the current one is still streaming, so the encoder
//!    rarely waits. Nothing is encoded twice, so the quality is that of a
//!    single encode.
//!
//! Window boundaries are chosen at clip edges, preferring points that cut no
//! video clip in two (a clip that is cut is re-opened at the right source
//! frame, which is exact but is a second seek). At most [`MAX_VIDEO_INPUTS`]
//! picture clips and [`MAX_AUDIO_INPUTS`] sound clips are open per window.
//!
//! ## What a window renders
//!
//! * **Video.** A black canvas of the project size and frame rate, with every
//!   picture clip composited over it, bottom track first, like the preview.
//!   Each clip is fitted ("contain") and centred, and shown only while it is
//!   on the timeline (`enable=between(t,…)`). Video clips are normalised to
//!   the project frame rate with the same `fps=R:start_time=0:round=up`
//!   filter the preview decoder uses. Alpha is preserved. HLG and PQ sources
//!   are tone mapped to SDR BT.709 (see [`crate::hdr`]).
//! * **Audio.** Every clip with sound on an un-muted track is converted to
//!   48 kHz stereo float, placed with a sample-accurate `adelay` and summed
//!   with `amix` (no normalisation, like the preview mixer). A timeline
//!   without sound exports without an audio stream.
//! * **Sources.** Exports read the *original* files, never proxies. Stills are
//!   decoded with the `image` crate (EXIF orientation, exact alpha), like the
//!   preview, and handed to ffmpeg as temporary PNGs.
//! * **Output.** [`timeline::Encoding::ffmpeg_args`] picks the codec, plus
//!   constant frame rate and BT.709 tags. The result is written to
//!   `.<name>.partial` and renamed when ffmpeg succeeds, so a cancelled or
//!   failed export never leaves a truncated file at the destination.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, bail};
use timeline::{Clip, ClipKind, Frame, Media, MediaId, MediaKind, Timeline, VideoCodec};

use crate::ffmpeg::ffmpeg;
use crate::hdr::Colorimetry;

/// Sample rate of the exported audio.
pub const AUDIO_RATE: u32 = 48_000;

/// Most picture clips (decoders) one video window opens. The next window is
/// started early, so up to twice this many are open at the busiest moment.
pub const MAX_VIDEO_INPUTS: usize = 16;

/// Most sound clips one audio window opens.
pub const MAX_AUDIO_INPUTS: usize = 32;

/// Extra source time read past each clip's end. The filters cut the clip to
/// its exact length; this only makes sure the decoder never stops early.
const READ_MARGIN_S: f64 = 0.5;

/// Bytes per audio sample frame in the temporary file (stereo `f32`).
const AUDIO_FRAME_BYTES: u64 = 8;

/// How many clips each window may open. See [`MAX_VIDEO_INPUTS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub video_inputs: usize,
    pub audio_inputs: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { video_inputs: MAX_VIDEO_INPUTS, audio_inputs: MAX_AUDIO_INPUTS }
    }
}

/// Which clips a window pass renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    Video,
    Audio,
}

/// One ffmpeg input: options placed before `-i`, then the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub options: Vec<String>,
    pub path: PathBuf,
}

/// Inputs and `filter_complex` graph of one ffmpeg run. The graph's single
/// output is labelled `[vout]` (video) or `[aout]` (audio).
#[derive(Clone, Debug, PartialEq)]
pub struct Graph {
    pub inputs: Vec<Input>,
    pub filter: String,
}

/// What one window `[start, end)` of the timeline renders.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub video: Graph,
    /// `None` if no clip in the window has sound.
    pub audio: Option<Graph>,
    /// Window length in frames.
    pub frames: Frame,
    /// Window length in audio samples (per channel).
    pub samples: i64,
    /// Picture clips (or pieces of clips) composited in the window.
    pub picture_clips: usize,
    /// Sound clips (or pieces) mixed in the window.
    pub audio_clips: usize,
}

/// Things the plan needs that come from outside the document.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// Image media → PNG rendered by [`export`]; an image that isn't here is
    /// read from its own file.
    pub stills: HashMap<MediaId, PathBuf>,
    /// How each video source encodes colour (HDR gets tone mapped, other
    /// non-BT.709 material converted). Media that isn't here is taken as
    /// BT.709.
    pub color: HashMap<MediaId, Colorimetry>,
    /// Folder holding the colour-correction LUTs (see [`crate::color::write_lut`],
    /// which [`export`] calls for every graded clip before rendering).
    pub lut_dir: PathBuf,
}

fn secs(s: f64) -> String {
    format!("{s:.6}")
}

fn wants_picture(clip: &Clip, m: &Media, hidden: bool) -> bool {
    clip.has_picture() && !hidden && (clip.kind == ClipKind::Image || m.info.has_video)
}

fn wants_audio(clip: &Clip, m: &Media, muted: bool) -> bool {
    clip.has_audio() && !muted && m.info.has_audio
}

/// Plan for the whole timeline as a single window (what tests inspect; the
/// export itself renders [`windows`]).
pub fn plan(tl: &Timeline, ctx: &Context) -> anyhow::Result<Plan> {
    plan_window(tl, ctx, 0, tl.duration())
}

/// Builds the inputs and filter graphs that render frames `[a, b)`.
///
/// Clips that cross a window edge are cut to it: the piece starts at the
/// matching source frame and is placed relative to `a`.
pub fn plan_window(tl: &Timeline, ctx: &Context, a: Frame, b: Frame) -> anyhow::Result<Plan> {
    tl.validate()?;
    let total = tl.duration();
    if total < 1 {
        bail!("the timeline is empty, there is nothing to export");
    }
    if a < 0 || a >= b || b > total {
        bail!("window {a}..{b} is outside the timeline (0..{total})");
    }
    let fr = tl.frame_rate;
    let rate = format!("{}/{}", fr.num, fr.den);
    let (w, h) = (tl.width, tl.height);
    // Cumulative rounding: windows and the clips inside them tile exactly.
    let sample = |f: Frame| (fr.frame_to_seconds(f) * AUDIO_RATE as f64).round() as i64;

    let mut vin: Vec<Input> = Vec::new();
    let mut ain: Vec<Input> = Vec::new();
    let mut vf: Vec<String> = Vec::new();
    let mut af: Vec<String> = Vec::new();
    let mut audio_labels: Vec<String> = Vec::new();

    vf.push(format!("color=c=black:s={w}x{h}:r={rate},format=yuv420p,trim=end_frame={}[v0]", b - a));
    let mut top = "v0".to_string();
    let mut layers = 0;

    // Bottom track first, so upper tracks end up on top.
    for (ti, track) in tl.tracks.iter().enumerate().rev() {
        for clip in &track.clips {
            let (lo, hi) = (clip.start.max(a), clip.end().min(b));
            if lo >= hi {
                continue;
            }
            let m = tl.media(clip.media)?;
            let (picture, sound) = (wants_picture(clip, m, track.hidden), wants_audio(clip, m, track.muted));
            let image = clip.kind == ClipKind::Image;
            let src_in = if image { 0 } else { clip.source_in + (lo - clip.start) };
            let (dur, rel) = (hi - lo, lo - a);
            let read_s = fr.frame_to_seconds(dur) + READ_MARGIN_S;

            if picture {
                let idx = vin.len();
                if image {
                    let options = vec!["-loop".into(), "1".into(), "-framerate".into(), rate.clone(), "-t".into(), secs(read_s)];
                    let path = ctx.stills.get(&m.id).cloned().unwrap_or_else(|| m.info.path.clone());
                    vin.push(Input { options, path });
                } else {
                    let options = vec!["-ss".into(), secs(fr.frame_to_seconds(src_in)), "-t".into(), secs(read_s)];
                    vin.push(Input { options, path: m.info.path.clone() });
                }
                layers += 1;
                let label = format!("c{layers}");
                let next = format!("v{layers}");
                // Stills (RGB) are converted to YUV with the BT.709 matrix, which
                // is what the output is tagged with. HDR is tone mapped to SDR
                // after scaling: the tone mapper is slow at full resolution.
                let color = ctx.color.get(&m.id).copied().unwrap_or_default();
                let (matrix, mut tail) = match (color.hdr, color.to_bt709_filter(), image, m.info.has_alpha) {
                    (Some(hdr), ..) => ("", format!(",{}", hdr.tonemap_filter())),
                    (None, _, true, alpha) => (
                        ":out_color_matrix=bt709:out_range=tv",
                        if alpha { ",format=yuva420p".into() } else { ",format=yuv420p".into() },
                    ),
                    (None, Some(convert), false, _) => ("", format!(",{convert},format=yuv420p")),
                    (None, None, false, true) => ("", ",format=yuva420p".into()),
                    (None, None, false, false) => ("", String::new()),
                };
                tail.push_str(&grade_filter(tl, ctx, ti, clip, lo, hi, a, m.info.has_alpha));
                let src = if image {
                    format!("[{idx}:v:0]fps={rate},")
                } else {
                    format!("[{idx}:v:0]fps={rate}:start_time=0:round=up,")
                };
                // One frame more than the clip shows: `overlay` can drop a
                // secondary stream's last frame when the stream ends at that
                // frame's timestamp, which left a black frame at clip ends.
                // The extra frame gives the last one a successor; `enable`
                // hides it.
                let feed = dur + 1;
                vf.push(format!(
                    "{src}tpad=stop=-1:stop_mode=clone,trim=end_frame={feed},\
                     setpts=(N+{rel})/({rate})/TB,\
                     scale={w}:{h}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=bicubic{matrix}{tail}[{label}]"
                ));
                // Half a frame of slack on both sides keeps the boundary frames
                // exact despite floating point.
                let on = fr.frame_to_seconds(rel) - fr.frame_duration() / 2.0;
                let off = fr.frame_to_seconds(rel + dur) - fr.frame_duration() / 2.0;
                vf.push(format!(
                    "[{top}][{label}]overlay=x=(main_w-overlay_w)/2:y=(main_h-overlay_h)/2:\
                     eof_action=pass:repeatlast=0:enable='between(t,{},{})'[{next}]",
                    secs(on),
                    secs(off)
                ));
                top = next;
            }

            if sound {
                let idx = ain.len();
                let options = vec!["-ss".into(), secs(fr.frame_to_seconds(src_in)), "-t".into(), secs(read_s)];
                ain.push(Input { options, path: m.info.path.clone() });
                let label = format!("a{}", audio_labels.len());
                let samples = sample(hi) - sample(lo);
                let delay = sample(lo) - sample(a);
                af.push(format!(
                    "[{idx}:a:0]aformat=sample_rates={AUDIO_RATE}:sample_fmts=fltp:channel_layouts=stereo,\
                     apad,atrim=end_sample={samples},asetpts=PTS-STARTPTS,adelay={delay}S|{delay}S[{label}]"
                ));
                audio_labels.push(label);
            }
        }
    }
    let picture_clips = layers;
    vf.push(format!("[{top}]null[vout]"));

    let samples = sample(b) - sample(a);
    let audio_clips = audio_labels.len();
    let audio = (audio_clips > 0).then(|| {
        let ins: String = audio_labels.iter().map(|l| format!("[{l}]")).collect();
        af.push(format!(
            "{ins}amix=inputs={audio_clips}:normalize=0:duration=longest:dropout_transition=0,\
             apad,atrim=end_sample={samples}[aout]"
        ));
        Graph { inputs: ain, filter: af.join(";\n") }
    });

    Ok(Plan {
        video: Graph { inputs: vin, filter: vf.join(";\n") },
        audio,
        frames: b - a,
        samples,
        picture_clips,
        audio_clips,
    })
}

/// Quotes a path for a filter option value.
fn filter_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "\\\\").replace('\'', "'\\\\\\''");
    format!("'{s}'")
}

/// Filters that colour correct the piece `[lo, hi)` of `clip` (on the
/// track at `ti`) in a window starting at `a`, or `""` if nothing grades
/// it. The piece arrives as BT.709 limited-range YUV (see `plan_window`)
/// and leaves the same way. In between it is RGB, graded by one `lut3d`
/// per run of frames with the same corrections, each enabled only while
/// its run is on screen.
#[allow(clippy::too_many_arguments)]
fn grade_filter(tl: &Timeline, ctx: &Context, ti: usize, clip: &Clip, lo: Frame, hi: Frame, a: Frame, alpha: bool) -> String {
    let runs: Vec<_> = tl.grade_runs(ti, clip, lo, hi).into_iter().filter(|(.., g)| !g.is_empty()).collect();
    if runs.is_empty() {
        return String::new();
    }
    let fr = tl.frame_rate;
    let (rgb, yuv) = if alpha { ("gbrap", "yuva420p") } else { ("gbrp", "yuv420p") };
    let mut out = format!(",scale=in_color_matrix=bt709:in_range=tv,format={rgb}");
    let whole = runs.len() == 1 && runs[0].0 == lo && runs[0].1 == hi;
    for (s, e, chain) in &runs {
        let path = filter_path(&crate::color::lut_path(&ctx.lut_dir, chain));
        out.push_str(&format!(",lut3d=file={path}:interp=tetrahedral"));
        if !whole {
            let on = fr.frame_to_seconds(s - a) - fr.frame_duration() / 2.0;
            let off = fr.frame_to_seconds(e - a) - fr.frame_duration() / 2.0;
            out.push_str(&format!(":enable='between(t,{},{})'", secs(on), secs(off)));
        }
    }
    out.push_str(&format!(",scale=out_color_matrix=bt709:out_range=tv,format={yuv}"));
    out
}

/// Writes the LUT of every colour-corrected run of every picture clip.
fn write_luts(tl: &Timeline, dir: &Path) -> anyhow::Result<()> {
    for (ti, track) in tl.tracks.iter().enumerate().filter(|(_, t)| !t.hidden) {
        for clip in track.clips.iter().filter(|c| c.has_picture()) {
            for (.., chain) in tl.grade_runs(ti, clip, clip.start, clip.end()) {
                if !chain.is_empty() {
                    crate::color::write_lut(dir, &chain).with_context(|| format!("cannot write a LUT in {}", dir.display()))?;
                }
            }
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Windows
// ----------------------------------------------------------------------

struct Item {
    start: Frame,
    end: Frame,
    /// Cost of cutting this clip in two at a window boundary.
    cost: u32,
}

fn items(tl: &Timeline, pass: Pass) -> Vec<Item> {
    let mut out = Vec::new();
    for track in &tl.tracks {
        for clip in &track.clips {
            let Ok(m) = tl.media(clip.media) else { continue };
            let cost = match pass {
                // A cut video clip is reopened with a second seek: avoid it. Cutting a still is free.
                Pass::Video if wants_picture(clip, m, track.hidden) => match clip.kind {
                    ClipKind::Image => 0,
                    _ => 1000,
                },
                Pass::Audio if wants_audio(clip, m, track.muted) => 1,
                _ => continue,
            };
            out.push(Item { start: clip.start, end: clip.end(), cost });
        }
    }
    out.sort_by_key(|i| (i.start, i.end));
    out
}

/// Splits `[0, duration)` into consecutive windows that open at most `max`
/// clips of `pass` each. Boundaries fall on clip edges; among the possible
/// ones the one that cuts the fewest (and cheapest) clips wins, then the
/// latest. A moment where more than `max` clips overlap exceeds the limit
/// rather than cutting at a place that doesn't help.
pub fn windows(tl: &Timeline, pass: Pass, max: usize) -> Vec<(Frame, Frame)> {
    let total = tl.duration();
    let max = max.max(1);
    let items = items(tl, pass);
    let mut bounds: Vec<Frame> = items.iter().flat_map(|i| [i.start, i.end]).filter(|f| *f > 0 && *f < total).collect();
    bounds.push(total);
    bounds.sort_unstable();
    bounds.dedup();

    let mut out = Vec::new();
    let mut a = 0;
    while a < total {
        // The first `max + 1` clips that are still alive after `a`, by start.
        let near: Vec<&Item> = items.iter().filter(|i| i.end > a).take(max + 1).collect();
        // A window may end at or before the start of the clip that would be number max + 1.
        let limit = if near.len() > max { near[max].start } else { total };
        let first = bounds.partition_point(|x| *x <= a);
        let last = bounds.partition_point(|x| *x <= limit);
        let b = if first >= last {
            bounds.get(first).copied().unwrap_or(total)
        } else {
            bounds[first..last]
                .iter()
                .copied()
                .min_by_key(|c| {
                    let cut: u32 = near.iter().filter(|i| i.start < *c && *c < i.end).map(|i| i.cost).sum();
                    (cut, std::cmp::Reverse(*c))
                })
                .unwrap_or(total)
        };
        out.push((a, b));
        a = b;
    }
    out
}

// ----------------------------------------------------------------------
// Running ffmpeg
// ----------------------------------------------------------------------

/// Exports that are running right now, so [`kill_running_exports`] can stop
/// them when the application quits (an orphaned ffmpeg would keep encoding).
static RUNNING: Mutex<Vec<(u64, Arc<Session>)>> = Mutex::new(Vec::new());
static NEXT_RUN: AtomicU64 = AtomicU64::new(0);

/// The ffmpeg processes of one export, and the files to delete if it is
/// stopped from outside.
struct Session {
    children: Mutex<Vec<Arc<Mutex<Child>>>>,
    killed: AtomicBool,
    cleanup: Vec<PathBuf>,
}

impl Session {
    fn kill_all(&self) {
        let children = self.children.lock().unwrap();
        self.killed.store(true, Ordering::SeqCst);
        for c in children.iter() {
            let _ = c.lock().unwrap().kill();
        }
    }

    /// Starts `cmd` and registers it. Fails once the session was killed.
    fn spawn(&self, mut cmd: Command) -> anyhow::Result<Proc> {
        let mut children = self.children.lock().unwrap();
        if self.killed.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        let mut child = cmd.spawn().context("cannot start ffmpeg")?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take().map(|mut s: ChildStderr| {
            // Drain stderr on its own thread so a chatty ffmpeg can never block on a full pipe.
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = s.read_to_string(&mut text);
                text
            })
        });
        let child = Arc::new(Mutex::new(child));
        children.retain(|c| c.lock().unwrap().try_wait().ok().flatten().is_none());
        children.push(child.clone());
        Ok(Proc { child, stdin, stdout, stderr })
    }
}

/// A started ffmpeg with its pipes.
struct Proc {
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<std::thread::JoinHandle<String>>,
}

impl Proc {
    /// Waits for the process (without holding the lock, so a shutdown can
    /// still kill it) and returns its status and the last stderr line.
    fn finish(mut self) -> anyhow::Result<(ExitStatus, String)> {
        drop(self.stdin.take());
        let status = loop {
            if let Some(status) = self.child.lock().unwrap().try_wait().context("waiting for ffmpeg")? {
                break status;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let err = self.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unknown error").to_string();
        Ok((status, last))
    }
}

/// Removes an export from [`RUNNING`] when it ends, however it ends.
struct Registered(u64);

impl Drop for Registered {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|(id, _)| *id != self.0);
    }
}

/// Kills the ffmpeg processes of every running export and deletes their
/// partial and temporary files. Meant for application shutdown; the `export`
/// calls return errors.
pub fn kill_running_exports() {
    let running = std::mem::take(&mut *RUNNING.lock().unwrap());
    for (_, session) in running {
        session.kill_all();
        for path in &session.cleanup {
            let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        }
    }
}

/// Temporary directory holding rendered stills and the audio, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> anyhow::Result<Self> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        // The clock alone is not unique: macOS reports microseconds, and two
        // exports started together would share (and delete) one folder.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("whiplash-export-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Decodes every still used by a clip into a PNG (orientation applied, alpha
/// exact), at most canvas-sized, as the preview does.
fn render_stills(tl: &Timeline, dir: &Path) -> anyhow::Result<HashMap<MediaId, PathBuf>> {
    let mut out = HashMap::new();
    for track in &tl.tracks {
        for clip in track.clips.iter().filter(|c| c.kind == ClipKind::Image) {
            if out.contains_key(&clip.media) {
                continue;
            }
            let m = tl.media(clip.media)?;
            if m.info.kind != MediaKind::Image {
                continue;
            }
            let frame = crate::still::load_still(&m.info.path, tl.width, tl.height)
                .with_context(|| format!("cannot read {}", m.info.path.display()))?;
            // Frames are BGRA; PNG wants RGBA.
            let mut img = frame.image;
            for px in img.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let path = dir.join(format!("still-{}.png", m.id));
            img.save(&path).with_context(|| format!("cannot write {}", path.display()))?;
            out.insert(clip.media, path);
        }
    }
    Ok(out)
}

/// Colour description of every video source used (probed once per file).
fn find_color(tl: &Timeline) -> HashMap<MediaId, Colorimetry> {
    let mut out = HashMap::new();
    for track in tl.tracks.iter().filter(|t| !t.hidden) {
        for clip in track.clips.iter().filter(|c| c.kind == ClipKind::Video) {
            if out.contains_key(&clip.media) {
                continue;
            }
            if let Ok(m) = tl.media(clip.media) {
                out.insert(clip.media, crate::hdr::probe_color(&m.info.path));
            }
        }
    }
    out
}

fn render_command(graph: &Graph, output: &[&str]) -> Command {
    let mut cmd = ffmpeg();
    cmd.arg("-y");
    for input in &graph.inputs {
        cmd.args(&input.options).arg("-i").arg(&input.path);
    }
    cmd.arg("-filter_complex").arg(&graph.filter);
    cmd.args(output);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

/// Reads `source` to the end in large pieces, handing each to `sink`.
/// Returns how many bytes there were.
fn pump(source: &mut impl Read, buf: &mut [u8], mut sink: impl FnMut(&[u8]) -> anyhow::Result<()>) -> anyhow::Result<u64> {
    let mut total = 0;
    loop {
        let n = match source.read(buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        total += n as u64;
        sink(&buf[..n])?;
    }
}

/// Renders `tl` to `dst` (an existing file is replaced). Blocking: run it on
/// a background thread. `progress` receives values in `0..=1`; setting
/// `cancel` stops ffmpeg promptly, returns an error and leaves nothing at
/// `dst`.
pub fn export(tl: &Timeline, dst: &Path, cancel: &AtomicBool, progress: impl FnMut(f64)) -> anyhow::Result<()> {
    export_with(tl, dst, cancel, Limits::default(), progress)
}

/// [`export`] with explicit window sizes (tests use small ones).
pub fn export_with(
    tl: &Timeline,
    dst: &Path,
    cancel: &AtomicBool,
    limits: Limits,
    mut progress: impl FnMut(f64),
) -> anyhow::Result<()> {
    let dir = dst.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !dir.is_dir() {
        bail!("the folder {} does not exist", dir.display());
    }
    let name = dst.file_name().context("export path has no file name")?.to_string_lossy().into_owned();
    let partial = dir.join(format!(".{name}.partial"));
    tl.validate()?;
    if tl.duration() < 1 {
        bail!("the timeline is empty, there is nothing to export");
    }

    let temp = TempDir::new()?;
    let session = Arc::new(Session {
        children: Mutex::new(Vec::new()),
        killed: AtomicBool::new(false),
        cleanup: vec![partial.clone(), temp.0.clone()],
    });
    let run_id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
    RUNNING.lock().unwrap().push((run_id, session.clone()));
    let _registered = Registered(run_id);

    // Cancelling kills the processes, which also unblocks any pipe we are waiting on.
    let finished = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    session.kill_all();
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        let r = render(tl, &temp.0, &partial, &session, limits, &mut progress);
        finished.store(true, Ordering::Relaxed);
        r
    });
    if cancel.load(Ordering::Relaxed) {
        session.kill_all();
        let _ = std::fs::remove_file(&partial);
        bail!("cancelled");
    }
    if let Err(e) = result {
        // Also stops a renderer that was started early and is waiting on its pipe.
        session.kill_all();
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, dst).with_context(|| format!("cannot move the export to {}", dst.display()))?;
    progress(1.0);
    Ok(())
}

/// Runs both passes and the encoder, writing the container to `partial`.
fn render(
    tl: &Timeline,
    temp: &Path,
    partial: &Path,
    session: &Session,
    limits: Limits,
    progress: &mut impl FnMut(f64),
) -> anyhow::Result<()> {
    let total = tl.duration();
    let fr = tl.frame_rate;
    write_luts(tl, temp)?;
    let ctx = Context { stills: render_stills(tl, temp)?, color: find_color(tl), lut_dir: temp.to_path_buf() };

    // ---- Audio pass -----------------------------------------------------
    let has_audio = !items(tl, Pass::Audio).is_empty();
    let audio_share = if has_audio { 0.05 } else { 0.0 };
    let audio_path = temp.join("audio.f32le");
    let mut buf = vec![0u8; 4 << 20];
    if has_audio {
        let mut file = std::io::BufWriter::new(std::fs::File::create(&audio_path)?);
        let wins = windows(tl, Pass::Audio, limits.audio_inputs);
        for (i, (a, b)) in wins.iter().enumerate() {
            let plan = plan_window(tl, &ctx, *a, *b)?;
            let want = plan.samples as u64 * AUDIO_FRAME_BYTES;
            let got = match &plan.audio {
                // Nothing to mix here: silence of exactly the right length.
                None => {
                    let zeros = vec![0u8; 1 << 20];
                    let mut left = want;
                    while left > 0 {
                        let n = left.min(zeros.len() as u64) as usize;
                        file.write_all(&zeros[..n])?;
                        left -= n as u64;
                    }
                    want
                }
                Some(graph) => {
                    let cmd = render_command(graph, &["-map", "[aout]", "-f", "f32le", "-"]);
                    let mut proc = session.spawn(cmd)?;
                    let mut out = proc.stdout.take().context("ffmpeg stdout")?;
                    let got = pump(&mut out, &mut buf, |chunk| Ok(file.write_all(chunk)?));
                    let (status, err) = proc.finish()?;
                    let got = got?;
                    if !status.success() {
                        bail!("ffmpeg failed: {err}");
                    }
                    got
                }
            };
            if got != want {
                bail!("the audio of {} .. {} came out {got} bytes instead of {want}", fr.timecode(*a), fr.timecode(*b));
            }
            progress(((i + 1) as f64 / wins.len() as f64) * audio_share);
        }
        file.flush()?;
    }

    // ---- Encoder --------------------------------------------------------
    let (w, h) = (tl.width as u64, tl.height as u64);
    let frame_bytes = w * h * 3 / 2;
    let rate = format!("{}/{}", fr.num, fr.den);
    let mut cmd = ffmpeg();
    cmd.arg("-y")
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-video_size", &format!("{w}x{h}"), "-framerate", &rate, "-i", "pipe:0"]);
    if has_audio {
        cmd.args(["-f", "f32le", "-ar", &AUDIO_RATE.to_string(), "-ac", "2", "-i"]).arg(&audio_path);
    }
    cmd.args(["-map", "0:v"]);
    if has_audio {
        cmd.args(["-map", "1:a"]);
    }
    // The raw frames carry no tags. They are BT.709 limited range by construction
    // (see `plan_window`); say so, or the encoder would "convert" them from BT.601.
    cmd.args(["-vf", "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"]);
    cmd.args(["-frames:v", &total.to_string(), "-fps_mode", "cfr", "-r", &rate]);
    for tag in ["-colorspace", "-color_primaries", "-color_trc"] {
        cmd.args([tag, "bt709"]);
    }
    cmd.args(tl.encoding.ffmpeg_args());
    cmd.args(["-sn", "-dn", "-f"]);
    cmd.arg(match tl.encoding.video_codec {
        VideoCodec::ProRes => "mov",
        _ => "mp4",
    });
    cmd.arg(partial);
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut encoder = session.spawn(cmd)?;
    let mut enc_in = encoder.stdin.take().context("ffmpeg stdin")?;

    // ---- Video pass -----------------------------------------------------
    let wins = windows(tl, Pass::Video, limits.video_inputs);
    let start_window = |(a, b): (Frame, Frame)| -> anyhow::Result<Proc> {
        let plan = plan_window(tl, &ctx, a, b)?;
        let n = plan.frames.to_string();
        let cmd = render_command(&plan.video, &["-map", "[vout]", "-frames:v", &n, "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
        session.spawn(cmd)
    };
    let mut written_frames: u64 = 0;
    let mut next = Some(start_window(wins[0])?);
    for (i, win) in wins.iter().enumerate() {
        let mut current = next.take().context("no renderer")?;
        // Start the following window now, so it is ready when this one is done.
        if let Some(following) = wins.get(i + 1) {
            next = Some(start_window(*following)?);
        }
        let mut out = current.stdout.take().context("ffmpeg stdout")?;
        let mut written: u64 = 0;
        let copied = pump(&mut out, &mut buf, |chunk| {
            enc_in.write_all(chunk).map_err(|e| anyhow::anyhow!("the encoder stopped: {e}"))?;
            written += chunk.len() as u64;
            let frames = written_frames + written / frame_bytes;
            progress(audio_share + (1.0 - audio_share) * (frames as f64 / total as f64).min(0.999));
            Ok(())
        });
        if let Err(e) = copied {
            // Stop everything first (a renderer blocked on its pipe would never
            // finish), then prefer the encoder's own explanation of what went wrong.
            drop(out);
            session.kill_all();
            let _ = current.finish();
            drop(enc_in);
            let (_, enc_err) = encoder.finish()?;
            bail!("{e} ({enc_err})");
        }
        let (status, err) = current.finish()?;
        if !status.success() {
            bail!("ffmpeg failed: {err}");
        }
        let expect = (win.1 - win.0) as u64 * frame_bytes;
        if written != expect {
            bail!("the video of {} .. {} came out {written} bytes instead of {expect}", fr.timecode(win.0), fr.timecode(win.1));
        }
        written_frames += (win.1 - win.0) as u64;
    }
    drop(enc_in);
    let (status, err) = encoder.finish()?;
    if !status.success() {
        bail!("ffmpeg failed: {err}");
    }
    Ok(())
}
