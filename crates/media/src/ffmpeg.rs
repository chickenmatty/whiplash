//! Locating and running the `ffmpeg`/`ffprobe` binaries.
//!
//! Every child process the crate starts goes through a [`Procs`] registry so
//! the owning component can kill all of its children when it is dropped
//! (killing a child also unblocks any worker thread reading its stdout).

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

/// Path of the `ffmpeg` binary: `$FFMPEG`, else the first `ffmpeg` on
/// `PATH`, else the usual Homebrew locations.
pub fn ffmpeg_path() -> &'static Path {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| find_tool("FFMPEG", "ffmpeg"))
}

/// Path of the `ffprobe` binary (`$FFPROBE` override, same search as
/// [`ffmpeg_path`]).
pub fn ffprobe_path() -> &'static Path {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| find_tool("FFPROBE", "ffprobe"))
}

fn find_tool(env: &str, name: &str) -> PathBuf {
    if let Some(p) = std::env::var_os(env).filter(|p| !p.is_empty()) {
        return p.into();
    }
    // Apps launched from Finder do not inherit the shell's PATH, so the
    // Homebrew prefixes are searched as a fallback.
    let path = std::env::var_os("PATH").unwrap_or_default();
    let fallback: [OsString; 2] = ["/opt/homebrew/bin".into(), "/usr/local/bin".into()];
    std::env::split_paths(&path)
        .chain(fallback.iter().map(PathBuf::from))
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}

/// An `ffmpeg` command with quiet, non-interactive defaults.
pub fn ffmpeg() -> Command {
    let mut cmd = Command::new(ffmpeg_path());
    cmd.args(["-hide_banner", "-nostdin", "-v", "error"]);
    cmd
}

/// Registry of running child processes owned by one component.
#[derive(Default)]
pub struct Procs {
    inner: Mutex<ProcsInner>,
}

#[derive(Default)]
struct ProcsInner {
    next_id: u64,
    children: HashMap<u64, Child>,
    closed: bool,
}

/// A running child registered in [`Procs`]. Dropping it kills the process.
pub struct Proc {
    procs: Arc<Procs>,
    id: u64,
    pub stdout: ChildStdout,
}

impl Procs {
    /// Spawns `cmd` with stdout piped (stdin/stderr null). Fails after
    /// [`Procs::kill_all`] so no new work starts during shutdown.
    pub fn spawn(self: &Arc<Self>, mut cmd: Command) -> io::Result<Proc> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut inner = self.inner.lock().unwrap();
        if inner.closed {
            return Err(io::Error::other("shutting down"));
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let id = inner.next_id;
        inner.next_id += 1;
        inner.children.insert(id, child);
        Ok(Proc { procs: self.clone(), id, stdout })
    }

    /// Spawns `cmd` and returns its whole stdout. Errors if the process
    /// exits unsuccessfully.
    pub fn run(self: &Arc<Self>, cmd: Command) -> io::Result<Vec<u8>> {
        let mut proc = self.spawn(cmd)?;
        let mut out = Vec::new();
        proc.stdout.read_to_end(&mut out)?;
        let child = self.inner.lock().unwrap().children.remove(&proc.id);
        match child.map(|mut c| c.wait()) {
            Some(Ok(status)) if status.success() => Ok(out),
            Some(Ok(status)) => Err(io::Error::other(format!("ffmpeg failed: {status}"))),
            Some(Err(e)) => Err(e),
            None => Err(io::Error::other("process was killed")),
        }
    }

    /// Kills every registered child and refuses new spawns.
    pub fn kill_all(&self) {
        let children: Vec<Child> = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed = true;
            inner.children.drain().map(|(_, c)| c).collect()
        };
        for mut c in children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let child = self.procs.inner.lock().unwrap().children.remove(&self.id);
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Reads exactly `buf.len()` bytes. Returns `Ok(false)` on end of stream
/// (including a truncated trailing frame).
pub fn read_frame(r: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Converts little-endian f32 bytes (ffmpeg `-f f32le`) to samples.
pub fn f32le_to_vec(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}
