//! Control protocol shared by the GUI's control socket and the `vectl` CLI.
//!
//! Transport: newline-delimited JSON. Each line is one [`Request`]; the
//! server answers each with exactly one line containing a [`Response`].
//!
//! Default socket path: `$VIDEO_EDITOR_SOCKET` or `/tmp/video-editor.sock`.
//!
//! ```json
//! {"req":"import","path":"/clips/a.mp4","track":1,"start":0}
//! {"req":"edit","command":{"op":"separate_audio","clip":4}}
//! {"req":"state"}
//! ```

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::command::{Command, Outcome};
use crate::model::{ClipId, Gap, MediaId, ProxySize, TrackId};
use crate::time::Frame;
use crate::timeline::Timeline;

pub const SOCKET_ENV: &str = "VIDEO_EDITOR_SOCKET";
pub const DEFAULT_SOCKET: &str = "/tmp/video-editor.sock";

pub fn socket_path() -> PathBuf {
    std::env::var_os(SOCKET_ENV).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "req", rename_all = "snake_case")]
pub enum Request {
    /// Apply an editing command (one undo step).
    Edit { command: Command },
    /// Probe a file, register it and (if `track` is given or `place` is true)
    /// place it on the timeline. `track` defaults to the first track (a track
    /// is created if none exist); `start` defaults to the end of that track.
    Import {
        path: PathBuf,
        #[serde(default)]
        track: Option<TrackId>,
        #[serde(default)]
        start: Option<Frame>,
        #[serde(default = "yes")]
        place: bool,
    },
    /// Return the full timeline document plus UI/playback state.
    State,
    Undo,
    Redo,
    /// Move the playhead (clamped to >= 0).
    Seek { frame: Frame },
    Play,
    Pause,
    /// Select clips in the UI (empty = clear).
    Select { clips: Vec<ClipId> },
    Save { path: PathBuf },
    Load { path: PathBuf },
    /// Set the timeline zoom in pixels per second.
    Zoom { pixels_per_second: f64 },
    /// Start generating proxies in the background (`media` defaults to every
    /// video in the project). Progress is reported in `SessionState::proxy_job`.
    GenerateProxies {
        size: ProxySize,
        #[serde(default)]
        media: Option<Vec<MediaId>>,
        /// Re-encode videos that already have a proxy. By default they are
        /// skipped.
        #[serde(default)]
        force: bool,
    },
    /// Stop a running proxy job (finished proxies are kept).
    CancelProxies,
    /// Render the timeline to a video file in the background, using the
    /// project's encoding settings and the original media (never proxies).
    /// The container follows the codec (`.mp4`, or `.mov` for ProRes);
    /// `path` is used as given. An existing file is only replaced with
    /// `overwrite`. Progress is reported in `SessionState::export_job`, the
    /// outcome in `SessionState::last_export`.
    Export {
        path: PathBuf,
        #[serde(default)]
        overwrite: bool,
    },
    /// Stop a running export (nothing is written to the destination).
    CancelExport,
}

fn yes() -> bool {
    true
}

/// Live state that is not part of the document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub playhead: Frame,
    pub playing: bool,
    pub selected_clips: Vec<ClipId>,
    pub selected_track: Option<TrackId>,
    /// Gap selected in the UI (click a gap; Delete closes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_gap: Option<Gap>,
    pub pixels_per_second: f64,
    pub revision: u64,
    pub can_undo: bool,
    pub can_redo: bool,
    /// Running proxy generation, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_job: Option<ProxyJobStatus>,
    /// Running export, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_job: Option<ExportJobStatus>,
    /// How the most recent export ended (kept until the next one starts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_export: Option<ExportResult>,
}

/// Progress of a background export.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExportJobStatus {
    pub path: PathBuf,
    /// 0..=1
    pub progress: f64,
}

/// How an export ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExportResult {
    pub path: PathBuf,
    /// True if the file was written.
    pub ok: bool,
    /// Why it failed, or `"cancelled"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Progress of a background proxy job.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProxyJobStatus {
    /// Files finished (created or failed) so far.
    pub done: usize,
    /// Files this job encodes (videos that already had a proxy aren't counted).
    pub total: usize,
    /// Proxies created so far by this job.
    #[serde(default)]
    pub created: usize,
    /// Videos skipped because they already had a proxy.
    #[serde(default)]
    pub skipped: usize,
    /// File being encoded now.
    pub current: Option<String>,
    /// Progress of the current file, 0..=1.
    pub progress: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    Ok {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
    },
    State {
        timeline: Box<Timeline>,
        session: SessionState,
    },
    Error {
        message: String,
    },
}

impl Response {
    pub fn ok() -> Self {
        Response::Ok { outcome: None }
    }
    pub fn outcome(o: Outcome) -> Self {
        Response::Ok { outcome: Some(o) }
    }
    pub fn error(e: impl std::fmt::Display) -> Self {
        Response::Error { message: e.to_string() }
    }
}
