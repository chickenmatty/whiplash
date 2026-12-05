//! `vectl` — inspect and edit the video editor's timeline from the command
//! line.
//!
//! * **Live** (default): sends one protocol [`Request`] per line to the
//!   running app's control socket and prints the [`Response`].
//! * **Offline** (`--project file.vproj`): applies the same requests to a
//!   project file with the same semantics as the app, then saves it back
//!   atomically.

mod backend;
mod frames;
mod summary;

use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use timeline::{ClipId, Command, FrameRate, MediaId, Request, Response, TrackId};

use backend::Backend;
use frames::FrameArg;

#[derive(Parser, Debug)]
#[command(name = "vectl", version, about = "Inspect and edit the video editor timeline", long_about = None)]
struct Cli {
    /// Edit a project file offline instead of talking to the running app.
    /// Created if missing (see --fps / --size).
    #[arg(long, short = 'p', global = true, value_name = "FILE.vproj")]
    project: Option<PathBuf>,

    /// Control socket of the running app [default: $VIDEO_EDITOR_SOCKET or /tmp/video-editor.sock].
    #[arg(long, global = true, value_name = "PATH")]
    socket: Option<PathBuf>,

    /// Frame rate for a newly created offline project (`30`, `29.97`, `30000/1001`).
    #[arg(long, global = true, default_value = "30", value_name = "RATE")]
    fps: String,

    /// Canvas size for a newly created offline project.
    #[arg(long, global = true, default_value = "1920x1080", value_name = "WxH")]
    size: String,

    /// Print responses as single-line JSON instead of pretty JSON.
    #[arg(long, global = true)]
    compact: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

/// Frame values accept frames (`90`), seconds (`2.5s`) or timecode
/// (`HH:MM:SS:FF`), converted at the project frame rate (nearest frame).
#[derive(Subcommand, Debug)]
enum Cmd {
    /// Print the timeline (JSON, or a table with --summary).
    State {
        #[arg(long, short)]
        summary: bool,
    },
    /// Probe a media file, register it and (unless --no-place) put it on the timeline.
    Import {
        path: PathBuf,
        /// Target track (default: first track, created if none exist).
        #[arg(long)]
        track: Option<u64>,
        /// Start frame (default: end of the target track).
        #[arg(long)]
        start: Option<FrameArg>,
        /// Only register the media, don't create a clip.
        #[arg(long)]
        no_place: bool,
    },
    /// Add a track (default: at the bottom).
    AddTrack {
        #[arg(long)]
        name: Option<String>,
        /// Insert position, 0 = top.
        #[arg(long)]
        index: Option<usize>,
    },
    /// Remove a track and all its clips.
    RemoveTrack { track: u64 },
    /// Move a track to a new index (0 = top).
    MoveTrack { track: u64, index: usize },
    /// Mute (or with --off unmute) a track.
    Mute {
        track: u64,
        #[arg(long)]
        off: bool,
    },
    /// Hide (or with --off show) a track.
    Hide {
        track: u64,
        #[arg(long)]
        off: bool,
    },
    /// Place registered media on a track.
    AddClip {
        #[arg(long)]
        track: u64,
        #[arg(long)]
        media: u64,
        #[arg(long)]
        start: FrameArg,
        #[arg(long)]
        source_in: Option<FrameArg>,
        /// Default: rest of the source (5 s for images).
        #[arg(long)]
        duration: Option<FrameArg>,
    },
    /// Move a clip (optionally to another track).
    Move {
        clip: u64,
        #[arg(long)]
        track: u64,
        #[arg(long)]
        start: FrameArg,
    },
    /// Move a clip's left edge (right edge stays fixed).
    TrimStart { clip: u64, start: FrameArg },
    /// Move a clip's right edge (exclusive end frame).
    TrimEnd { clip: u64, end: FrameArg },
    /// Set a clip's duration.
    SetDuration { clip: u64, duration: FrameArg },
    /// Split a clip at a timeline frame strictly inside it.
    Split { clip: u64, at: FrameArg },
    /// Delete a clip (leaves a gap).
    Delete { clip: u64 },
    /// Split a linked video clip's audio into its own clip.
    SeparateAudio { clip: u64 },
    /// Close the gap containing FRAME on TRACK.
    DeleteGap { track: u64, frame: FrameArg },
    /// Close all gaps (on one track with --track).
    DeleteGaps {
        #[arg(long)]
        track: Option<u64>,
    },
    /// Show or change project settings: canvas size, frame rate, export
    /// encoding. With no options, prints the current settings. Changing the
    /// frame rate re-times all clips (positions kept in seconds).
    Settings {
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        /// New frame rate (`25`, `29.97`, `30000/1001`).
        #[arg(long, value_name = "RATE")]
        rate: Option<String>,
        /// Export video codec.
        #[arg(long, value_parser = ["h264", "h265", "prores"])]
        codec: Option<String>,
        /// Export quality preset (H.264/H.265).
        #[arg(long, value_parser = ["high", "medium", "low"])]
        quality: Option<String>,
        /// AAC audio bitrate in kb/s.
        #[arg(long, value_name = "KBPS")]
        audio_kbps: Option<u32>,
        /// Reset the export encoding to the default (H.264, high, AAC 192).
        #[arg(long, conflicts_with_all = ["codec", "quality", "audio_kbps"])]
        default_encoding: bool,
    },
    /// Undo the last edit (live only).
    Undo,
    /// Redo (live only).
    Redo,
    /// Move the playhead (live only).
    Seek { frame: FrameArg },
    /// Start playback (live only).
    Play,
    /// Pause playback (live only).
    Pause,
    /// Select clips in the UI; no ids clears the selection (live only).
    Select { clips: Vec<u64> },
    /// Save the project to PATH.
    Save { path: PathBuf },
    /// Load a project from PATH.
    Load { path: PathBuf },
    /// Set the timeline zoom in pixels per second (live only).
    Zoom { pixels_per_second: f64 },
    /// Generate proxies for the project's videos (background job in the live
    /// app; synchronous with --project). Size: --scale 0.75|0.5|0.25|… or
    /// --height PX. Videos that already have a proxy are skipped unless
    /// --force. Use --cancel to stop a running live job.
    Proxies {
        #[arg(long, conflicts_with_all = ["height", "cancel"])]
        scale: Option<f64>,
        #[arg(long, conflicts_with = "cancel")]
        height: Option<u32>,
        /// Only these media ids (default: every video).
        #[arg(long, num_args = 1..)]
        media: Vec<u64>,
        /// Re-encode videos that already have a proxy.
        #[arg(long, conflicts_with = "cancel")]
        force: bool,
        #[arg(long)]
        cancel: bool,
    },
    /// Render the timeline to a video file with the project's encoding
    /// settings (see `settings`). Live: starts a background job in the app;
    /// add --wait to block until it ends (exit code 1 if it failed).
    /// With --project: renders synchronously. Use --cancel to stop a running
    /// live export. An existing PATH is only replaced with --overwrite.
    Export {
        #[arg(required_unless_present = "cancel")]
        path: Option<PathBuf>,
        #[arg(long, conflicts_with = "cancel")]
        overwrite: bool,
        #[arg(long, conflicts_with = "cancel")]
        wait: bool,
        #[arg(long)]
        cancel: bool,
    },
    /// Send raw Request JSON, e.g. '{"req":"edit","command":{"op":"delete_all_gaps"}}'.
    /// Use `-` to read one request per line from stdin.
    Raw { json: String },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("vectl: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Absolute path as seen from the CLI's working directory (the app has its
/// own working directory, so relative paths must not be sent as-is).
fn absolute(p: PathBuf) -> PathBuf {
    std::path::absolute(&p).unwrap_or(p)
}

/// Returns Ok(true) if every response was a success.
fn run(cli: Cli) -> Result<bool> {
    let mut backend = match &cli.project {
        Some(path) => {
            let rate = frames::parse_rate(&cli.fps).context("--fps")?;
            let (w, h) = frames::parse_size(&cli.size).context("--size")?;
            Backend::offline(path.clone(), rate, w, h)?
        }
        None => Backend::live(cli.socket.clone().unwrap_or_else(timeline::protocol::socket_path))?,
    };
    let compact = cli.compact;

    let print = |resp: &Response| -> bool {
        let s = if compact { serde_json::to_string(resp) } else { serde_json::to_string_pretty(resp) };
        println!("{}", s.expect("response serializes"));
        !matches!(resp, Response::Error { .. })
    };

    let requests: Vec<Request> = match cli.cmd {
        Cmd::State { summary: true } => {
            let resp = backend.send(Request::State)?;
            let ok = match &resp {
                Response::State { timeline, session } => {
                    print!("{}", summary::summary(timeline, backend.is_live().then_some(session)));
                    true
                }
                other => print(other),
            };
            backend.finish()?;
            return Ok(ok);
        }
        Cmd::Raw { json } if json == "-" => {
            let mut ok = true;
            for (n, line) in std::io::stdin().lock().lines().enumerate() {
                let line = line.context("reading stdin")?;
                if line.trim().is_empty() {
                    continue;
                }
                let req: Request =
                    serde_json::from_str(&line).with_context(|| format!("stdin line {}: invalid request", n + 1))?;
                ok &= print(&backend.send(req)?);
            }
            backend.finish()?;
            return Ok(ok);
        }
        Cmd::Export { path: Some(path), overwrite, wait: true, .. } if backend.is_live() => {
            let ok = print(&backend.send(Request::Export { path: absolute(path), overwrite })?);
            if !ok {
                return Ok(false);
            }
            let result = backend.wait_for_export()?;
            let ok = result.as_ref().is_some_and(|r| r.ok);
            match result {
                Some(r) if r.ok => eprintln!("exported {}", r.path.display()),
                Some(r) => eprintln!("export failed: {}", r.error.unwrap_or_default()),
                None => eprintln!("export ended without a result"),
            }
            return Ok(ok);
        }
        cmd => build(cmd, &mut backend)?,
    };

    let mut ok = true;
    for req in requests {
        ok &= print(&backend.send(req)?);
    }
    backend.finish()?;
    Ok(ok)
}

/// Translates a subcommand into protocol requests, resolving seconds and
/// timecode arguments at the project frame rate (fetched lazily).
fn build(cmd: Cmd, backend: &mut Backend) -> Result<Vec<Request>> {
    let mut rate: Option<FrameRate> = None;
    let mut fr = |a: FrameArg| -> Result<i64> {
        if !a.needs_rate() {
            return Ok(a.to_frames(FrameRate::default()));
        }
        let r = match rate {
            Some(r) => r,
            None => {
                let r = backend.frame_rate()?;
                rate = Some(r);
                r
            }
        };
        Ok(a.to_frames(r))
    };
    let edit = |command: Command| Request::Edit { command };
    let req = match cmd {
        Cmd::State { .. } => Request::State,
        Cmd::Import { path, track, start, no_place } => Request::Import {
            path: absolute(path),
            track: track.map(TrackId),
            start: start.map(&mut fr).transpose()?,
            place: !no_place,
        },
        Cmd::AddTrack { name, index } => edit(Command::AddTrack { name, index }),
        Cmd::RemoveTrack { track } => edit(Command::RemoveTrack { track: TrackId(track) }),
        Cmd::MoveTrack { track, index } => edit(Command::MoveTrack { track: TrackId(track), index }),
        Cmd::Mute { track, off } => edit(Command::SetTrackMuted { track: TrackId(track), muted: !off }),
        Cmd::Hide { track, off } => edit(Command::SetTrackHidden { track: TrackId(track), hidden: !off }),
        Cmd::AddClip { track, media, start, source_in, duration } => edit(Command::AddClip {
            track: TrackId(track),
            media: MediaId(media),
            start: fr(start)?,
            source_in: source_in.map(&mut fr).transpose()?.unwrap_or(0),
            duration: duration.map(&mut fr).transpose()?,
        }),
        Cmd::Move { clip, track, start } => {
            edit(Command::MoveClip { clip: ClipId(clip), track: TrackId(track), start: fr(start)? })
        }
        Cmd::TrimStart { clip, start } => edit(Command::TrimStart { clip: ClipId(clip), start: fr(start)? }),
        Cmd::TrimEnd { clip, end } => edit(Command::TrimEnd { clip: ClipId(clip), end: fr(end)? }),
        Cmd::SetDuration { clip, duration } => {
            edit(Command::SetDuration { clip: ClipId(clip), duration: fr(duration)? })
        }
        Cmd::Split { clip, at } => edit(Command::SplitClip { clip: ClipId(clip), at: fr(at)? }),
        Cmd::Delete { clip } => edit(Command::DeleteClip { clip: ClipId(clip) }),
        Cmd::SeparateAudio { clip } => edit(Command::SeparateAudio { clip: ClipId(clip) }),
        Cmd::DeleteGap { track, frame } => edit(Command::DeleteGap { track: TrackId(track), frame: fr(frame)? }),
        Cmd::DeleteGaps { track: Some(t) } => edit(Command::DeleteAllGapsInTrack { track: TrackId(t) }),
        Cmd::DeleteGaps { track: None } => edit(Command::DeleteAllGaps),
        Cmd::Settings { width, height, rate, codec, quality, audio_kbps, default_encoding } => {
            let tl = backend.timeline()?;
            let frame_rate = rate.as_deref().map(frames::parse_rate).transpose().context("--rate")?;
            let mut enc = tl.encoding;
            if default_encoding {
                enc = timeline::Encoding::default();
            }
            if let Some(c) = codec {
                enc.video_codec = match c.as_str() {
                    "h265" => timeline::VideoCodec::H265,
                    "prores" => timeline::VideoCodec::ProRes,
                    _ => timeline::VideoCodec::H264,
                };
            }
            if let Some(q) = quality {
                enc.quality = match q.as_str() {
                    "medium" => timeline::Quality::Medium,
                    "low" => timeline::Quality::Low,
                    _ => timeline::Quality::High,
                };
            }
            if let Some(k) = audio_kbps {
                enc.audio_bitrate_kbps = k;
            }
            let change = timeline::SettingsChange {
                width,
                height,
                frame_rate,
                encoding: (enc != tl.encoding).then_some(enc),
            };
            if change == timeline::SettingsChange::default() {
                println!(
                    "{}x{} @ {}/{} fps ({:.3})\nencoding: {}",
                    tl.width,
                    tl.height,
                    tl.frame_rate.num,
                    tl.frame_rate.den,
                    tl.frame_rate.as_f64(),
                    tl.encoding.summary()
                );
                return Ok(Vec::new());
            }
            edit(Command::SetProjectSettings { change })
        }
        Cmd::Undo => Request::Undo,
        Cmd::Redo => Request::Redo,
        Cmd::Seek { frame } => Request::Seek { frame: fr(frame)? },
        Cmd::Play => Request::Play,
        Cmd::Pause => Request::Pause,
        Cmd::Select { clips } => Request::Select { clips: clips.into_iter().map(ClipId).collect() },
        Cmd::Save { path } => Request::Save { path: absolute(path) },
        Cmd::Load { path } => Request::Load { path: absolute(path) },
        Cmd::Zoom { pixels_per_second } => {
            if !(pixels_per_second.is_finite() && pixels_per_second > 0.0) {
                bail!("zoom must be a positive number of pixels per second");
            }
            Request::Zoom { pixels_per_second }
        }
        Cmd::Proxies { cancel: true, .. } => Request::CancelProxies,
        Cmd::Proxies { scale, height, media, force, .. } => {
            let size = match (scale, height) {
                (Some(s), None) => timeline::ProxySize::Scale(s),
                (None, Some(h)) => timeline::ProxySize::Height(h),
                _ => bail!("give --scale (e.g. 0.5) or --height (e.g. 540)"),
            };
            if size.dimensions(1920, 1080).is_none() {
                bail!("invalid proxy size");
            }
            Request::GenerateProxies {
                size,
                media: (!media.is_empty()).then(|| media.into_iter().map(MediaId).collect()),
                force,
            }
        }
        Cmd::Export { cancel: true, .. } => Request::CancelExport,
        Cmd::Export { path, overwrite, .. } => {
            Request::Export { path: absolute(path.context("give the file to write")?), overwrite }
        }
        Cmd::Raw { json } => serde_json::from_str(&json).context("invalid request JSON")?,
    };
    Ok(vec![req])
}
