//! Export: renders the whole timeline to one video file with a single ffmpeg
//! run.
//!
//! The timeline is turned into an ffmpeg `filter_complex` graph ([`plan`]):
//!
//! * **Video.** A black canvas of the project size and frame rate, with every
//!   picture clip composited over it, bottom track first, exactly like the
//!   preview. Each clip is fitted ("contain") and centred in the canvas, and
//!   is shown only while it is on the timeline (`enable=between(t,…)`).
//!   Video clips are normalised to the project frame rate with the same
//!   `fps=R:start_time=0:round=up` filter the preview decoder uses, so the
//!   export shows the frames the preview shows. Alpha is preserved.
//! * **Audio.** Every clip with audio on an un-muted track is converted to
//!   48 kHz stereo float, placed with a sample-accurate `adelay`, and summed
//!   with `amix` (no normalisation, like the preview mixer). A timeline
//!   without audio exports without an audio stream.
//! * **Sources.** Exports always read the *original* files, never proxies.
//!   Stills are decoded with the `image` crate (EXIF orientation, exact
//!   alpha), the same as the preview, and handed to ffmpeg as temporary PNGs.
//! * **Output.** [`Encoding::ffmpeg_args`] picks the codec, plus constant
//!   frame rate and BT.709 tags. The result is written to `<name>.partial`
//!   and renamed when ffmpeg succeeds, so a cancelled or failed export never
//!   leaves a truncated file at the destination.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail};
use timeline::{Clip, ClipKind, Frame, Media, MediaId, MediaKind, Timeline, VideoCodec};

use crate::ffmpeg::ffmpeg;

/// Sample rate of the exported audio.
pub const AUDIO_RATE: u32 = 48_000;

/// Extra source time read past each clip's end. The filters cut the clip to
/// its exact length; this only makes sure the decoder never stops early.
const READ_MARGIN_S: f64 = 0.5;

/// One ffmpeg input: options placed before `-i`, then the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub options: Vec<String>,
    pub path: PathBuf,
}

/// What an export runs: inputs, the filter graph and its output labels.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub inputs: Vec<Input>,
    pub filter: String,
    /// Output length in frames (the end of the last clip).
    pub frames: Frame,
    /// False if no clip contributes sound; the file then has no audio stream.
    pub has_audio: bool,
    /// Number of picture clips composited.
    pub picture_clips: usize,
    /// Number of audio clips mixed.
    pub audio_clips: usize,
}

fn secs(s: f64) -> String {
    format!("{s:.6}")
}

/// Builds the ffmpeg inputs and filter graph for `tl`.
///
/// `stills` maps image media to a pre-rendered PNG (see [`export`]); an image
/// that isn't in the map is read from its own file.
pub fn plan(tl: &Timeline, stills: &HashMap<MediaId, PathBuf>) -> anyhow::Result<Plan> {
    tl.validate()?;
    let total = tl.duration();
    if total < 1 {
        bail!("the timeline is empty, there is nothing to export");
    }
    let fr = tl.frame_rate;
    let (num, den) = (fr.num, fr.den);
    let rate = format!("{num}/{den}");
    let (w, h) = (tl.width, tl.height);

    let mut inputs: Vec<Input> = Vec::new();
    let mut filters: Vec<String> = Vec::new();
    let mut audio_labels: Vec<String> = Vec::new();
    let mut picture_clips = 0;

    // Opens `clip`'s source as an ffmpeg input and returns its index.
    let open = |inputs: &mut Vec<Input>, clip: &Clip, m: &Media| -> usize {
        let mut options: Vec<String> = Vec::new();
        let path = match clip.kind {
            ClipKind::Image => {
                options.extend(["-loop".into(), "1".into(), "-framerate".into(), rate.clone()]);
                options.extend(["-t".into(), secs(fr.frame_to_seconds(clip.duration) + READ_MARGIN_S)]);
                stills.get(&m.id).cloned().unwrap_or_else(|| m.info.path.clone())
            }
            _ => {
                options.extend(["-ss".into(), secs(fr.frame_to_seconds(clip.source_in))]);
                options.extend(["-t".into(), secs(fr.frame_to_seconds(clip.duration) + READ_MARGIN_S)]);
                m.info.path.clone()
            }
        };
        inputs.push(Input { options, path });
        inputs.len() - 1
    };

    // Canvas.
    filters.push(format!("color=c=black:s={w}x{h}:r={rate},format=yuv420p,trim=end_frame={total}[v0]"));
    let mut top = "v0".to_string();
    let mut layers = 0;

    // Bottom track first, so upper tracks end up on top.
    for track in tl.tracks.iter().rev() {
        for clip in &track.clips {
            let m = tl.media(clip.media)?;
            let wants_picture = clip.has_picture() && !track.hidden && (clip.kind == ClipKind::Image || m.info.has_video);
            let wants_audio = clip.has_audio() && !track.muted && m.info.has_audio;
            if !wants_picture && !wants_audio {
                continue;
            }
            let idx = open(&mut inputs, clip, m);

            if wants_picture {
                picture_clips += 1;
                layers += 1;
                let label = format!("c{layers}");
                let next = format!("v{layers}");
                // Convert RGB (stills) to YUV with the BT.709 matrix, which is
                // what the output is tagged with.
                let tail = match (clip.kind, m.info.has_alpha) {
                    (ClipKind::Image, true) => ",format=yuva420p",
                    (ClipKind::Image, false) => ",format=yuv420p",
                    (_, true) => ",format=yuva420p",
                    _ => "",
                };
                let matrix = if clip.kind == ClipKind::Image { ":out_color_matrix=bt709:out_range=tv" } else { "" };
                let src = if clip.kind == ClipKind::Image {
                    format!("[{idx}:v:0]fps={rate},")
                } else {
                    format!("[{idx}:v:0]fps={rate}:start_time=0:round=up,")
                };
                filters.push(format!(
                    "{src}tpad=stop=-1:stop_mode=clone,trim=end_frame={dur},\
                     setpts=(N+{start})/({rate})/TB,\
                     scale={w}:{h}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=bicubic{matrix}{tail}[{label}]",
                    dur = clip.duration,
                    start = clip.start,
                ));
                // Half a frame of slack on both sides keeps the boundary frames
                // exact despite floating point.
                let on = fr.frame_to_seconds(clip.start) - fr.frame_duration() / 2.0;
                let off = fr.frame_to_seconds(clip.end()) - fr.frame_duration() / 2.0;
                filters.push(format!(
                    "[{top}][{label}]overlay=x=(main_w-overlay_w)/2:y=(main_h-overlay_h)/2:\
                     eof_action=pass:repeatlast=0:enable='between(t,{},{})'[{next}]",
                    secs(on),
                    secs(off)
                ));
                top = next;
            }

            if wants_audio {
                let label = format!("a{}", audio_labels.len());
                let samples = (fr.frame_to_seconds(clip.duration) * AUDIO_RATE as f64).round() as i64;
                let delay = (fr.frame_to_seconds(clip.start) * AUDIO_RATE as f64).round() as i64;
                filters.push(format!(
                    "[{idx}:a:0]aformat=sample_rates={AUDIO_RATE}:sample_fmts=fltp:channel_layouts=stereo,\
                     apad,atrim=end_sample={samples},asetpts=PTS-STARTPTS,adelay={delay}S|{delay}S[{label}]"
                ));
                audio_labels.push(label);
            }
        }
    }

    filters.push(format!("[{top}]null[vout]"));

    let audio_clips = audio_labels.len();
    if audio_clips > 0 {
        let total_samples = (fr.frame_to_seconds(total) * AUDIO_RATE as f64).round() as i64;
        let ins: String = audio_labels.iter().map(|l| format!("[{l}]")).collect();
        filters.push(format!(
            "{ins}amix=inputs={audio_clips}:normalize=0:duration=longest:dropout_transition=0,\
             apad,atrim=end_sample={total_samples}[aout]"
        ));
    }

    Ok(Plan { inputs, filter: filters.join(";\n"), frames: total, has_audio: audio_clips > 0, picture_clips, audio_clips })
}

/// The full ffmpeg argument list (without the program name) for `plan`,
/// writing the container to `dst`.
pub fn ffmpeg_args(tl: &Timeline, plan: &Plan, dst: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["-y".into()];
    for input in &plan.inputs {
        a.extend(input.options.iter().map(OsString::from));
        a.push("-i".into());
        a.push(input.path.clone().into());
    }
    let mut opts: Vec<String> = vec!["-filter_complex".into(), plan.filter.clone(), "-map".into(), "[vout]".into()];
    if plan.has_audio {
        opts.extend(["-map".into(), "[aout]".into()]);
    }
    opts.extend(["-frames:v".into(), plan.frames.to_string()]);
    opts.extend(["-fps_mode".into(), "cfr".into(), "-r".into(), format!("{}/{}", tl.frame_rate.num, tl.frame_rate.den)]);
    for tag in ["-colorspace", "-color_primaries", "-color_trc"] {
        opts.extend([tag.into(), "bt709".into()]);
    }
    opts.extend(tl.encoding.ffmpeg_args());
    opts.extend(["-sn".into(), "-dn".into(), "-progress".into(), "pipe:1".into(), "-nostats".into(), "-f".into()]);
    opts.push(
        match tl.encoding.video_codec {
            VideoCodec::ProRes => "mov",
            _ => "mp4",
        }
        .into(),
    );
    a.extend(opts.into_iter().map(OsString::from));
    a.push(dst.into());
    a
}

/// Exports that are running right now, so [`kill_running_exports`] can stop
/// them when the application quits (an orphaned ffmpeg would keep encoding).
static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());
static NEXT_RUN: AtomicU64 = AtomicU64::new(0);

struct Running {
    id: u64,
    child: Arc<Mutex<Child>>,
    partial: PathBuf,
}

/// Removes an export from [`RUNNING`] when it ends, however it ends.
struct Registered(u64);

impl Drop for Registered {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|r| r.id != self.0);
    }
}

/// Kills the ffmpeg process of every running export and deletes its partial
/// file. Meant for application shutdown; the `export` calls return errors.
pub fn kill_running_exports() {
    let running = std::mem::take(&mut *RUNNING.lock().unwrap());
    for r in running {
        let _ = r.child.lock().unwrap().kill();
        let _ = std::fs::remove_file(&r.partial);
    }
}

/// Temporary directory holding rendered stills, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> anyhow::Result<Self> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("video-editor-export-{}-{nanos}", std::process::id()));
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

/// Renders `tl` to `dst` (an existing file is replaced). Blocking: run it on
/// a background thread. `progress` receives values in `0..=1`; setting
/// `cancel` stops ffmpeg promptly, returns an error and leaves nothing at
/// `dst`.
pub fn export(tl: &Timeline, dst: &Path, cancel: &AtomicBool, mut progress: impl FnMut(f64)) -> anyhow::Result<()> {
    let dir = dst.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !dir.is_dir() {
        bail!("the folder {} does not exist", dir.display());
    }
    let name = dst.file_name().context("export path has no file name")?.to_string_lossy().into_owned();
    let partial = dir.join(format!(".{name}.partial"));

    let temp = TempDir::new()?;
    let stills = render_stills(tl, &temp.0)?;
    let plan = plan(tl, &stills)?;
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    let total_s = tl.frame_rate.frame_to_seconds(plan.frames);

    let mut cmd = ffmpeg();
    cmd.args(ffmpeg_args(tl, &plan, &partial)).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("cannot start ffmpeg")?;
    let stdout = child.stdout.take().context("ffmpeg stdout")?;
    let mut stderr = child.stderr.take().context("ffmpeg stderr")?;
    let child = Arc::new(Mutex::new(child));
    let id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
    RUNNING.lock().unwrap().push(Running { id, child: child.clone(), partial: partial.clone() });
    let _registered = Registered(id);
    // Drain stderr on its own thread so a chatty ffmpeg can never block on a full pipe.
    let errors = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });

    let mut cancelled = false;
    for line in BufReader::new(stdout).lines() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            let _ = child.lock().unwrap().kill();
            break;
        }
        let Ok(line) = line else { break };
        // `out_time_us` is the output position in microseconds ("N/A" at the very start).
        if let Some(us) = line.strip_prefix("out_time_us=") {
            if let Ok(us) = us.trim().parse::<f64>() {
                progress((us / 1e6 / total_s).clamp(0.0, 0.999));
            }
        }
    }
    // Poll instead of blocking in `wait` with the lock held, so a shutdown can still kill it.
    let status = loop {
        if let Some(status) = child.lock().unwrap().try_wait().context("waiting for ffmpeg")? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stderr = errors.join().unwrap_or_default();
    if cancelled || cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&partial);
        bail!("cancelled");
    }
    if !status.success() {
        let _ = std::fs::remove_file(&partial);
        bail!("ffmpeg failed: {}", stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unknown error"));
    }
    std::fs::rename(&partial, dst).with_context(|| format!("cannot move the export to {}", dst.display()))?;
    progress(1.0);
    Ok(())
}
