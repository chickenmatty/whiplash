//! The [`Timeline`] document and every editing operation on it.
//!
//! All operations validate first and mutate second, so a failed operation
//! leaves the timeline untouched. Invariants maintained by every method:
//!
//! * clips on a track are sorted by `start` and never overlap;
//! * `start >= 0`, `duration >= 1`, `source_in >= 0`;
//! * video/audio clips never extend past the end of their source media;
//! * ids are never reused.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::*;
use crate::time::{Frame, FrameRate};

/// Default length given to an image when it is dropped on the timeline.
pub const DEFAULT_IMAGE_SECONDS: f64 = 5.0;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum EditError {
    #[error("clip {0} not found")]
    ClipNotFound(ClipId),
    #[error("track {0} not found")]
    TrackNotFound(TrackId),
    #[error("media {0} not found")]
    MediaNotFound(MediaId),
    #[error("clip would overlap clip {0} on the target track")]
    Overlap(ClipId),
    #[error("clips cannot start before frame 0")]
    NegativeStart,
    #[error("clip duration must be at least one frame")]
    EmptyClip,
    #[error("edit would extend past the source media ({available} frames available)")]
    OutOfSource { available: Frame },
    #[error("split point {0} is not strictly inside the clip")]
    BadSplitPoint(Frame),
    #[error("clip {0} has no linked audio to separate")]
    NotLinked(ClipId),
    #[error("no gap at frame {frame} on track {track}")]
    NoGap { track: TrackId, frame: Frame },
    #[error("media has no usable frames at this frame rate")]
    EmptyMedia,
    #[error("{0}")]
    Invalid(String),
}

pub type EditResult<T> = Result<T, EditError>;

/// The whole editable document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub frame_rate: FrameRate,
    /// Output canvas size used by the preview.
    pub width: u32,
    pub height: u32,
    /// Export encoding (defaults to H.264 / AAC in MP4).
    #[serde(default)]
    pub encoding: crate::settings::Encoding,
    pub media: Vec<Media>,
    /// Index 0 is the top track (top-most compositing layer).
    pub tracks: Vec<Track>,
    /// Next id to hand out. Optional in project files: missing or stale
    /// values are repaired by [`Timeline::ensure_fresh_ids`] (called by
    /// `Editor::new`/`replace`/`from_json`) so ids are never reused.
    #[serde(default)]
    next_id: u64,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new(FrameRate::fps(30), 1920, 1080)
    }
}

impl Timeline {
    pub fn new(frame_rate: FrameRate, width: u32, height: u32) -> Self {
        Self { frame_rate, width, height, encoding: Default::default(), media: Vec::new(), tracks: Vec::new(), next_id: 1 }
    }

    /// Makes sure the id counter is past every media/track/clip id in the
    /// document. Needed after deserializing a hand-written or stale project.
    pub fn ensure_fresh_ids(&mut self) {
        let max = self
            .media
            .iter()
            .map(|m| m.id.0)
            .chain(self.tracks.iter().map(|t| t.id.0))
            .chain(self.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id.0)))
            .max()
            .unwrap_or(0);
        self.next_id = self.next_id.max(max + 1).max(1);
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    // ------------------------------------------------------------------
    // Queries
    // ------------------------------------------------------------------

    /// Exclusive end of the last clip on any track.
    pub fn duration(&self) -> Frame {
        self.tracks.iter().map(Track::end).max().unwrap_or(0)
    }

    pub fn media(&self, id: MediaId) -> EditResult<&Media> {
        self.media.iter().find(|m| m.id == id).ok_or(EditError::MediaNotFound(id))
    }

    pub fn track_index(&self, id: TrackId) -> EditResult<usize> {
        self.tracks.iter().position(|t| t.id == id).ok_or(EditError::TrackNotFound(id))
    }

    pub fn track(&self, id: TrackId) -> EditResult<&Track> {
        Ok(&self.tracks[self.track_index(id)?])
    }

    fn track_mut(&mut self, id: TrackId) -> EditResult<&mut Track> {
        let i = self.track_index(id)?;
        Ok(&mut self.tracks[i])
    }

    /// `(track index, clip index)` of a clip.
    pub fn locate(&self, clip: ClipId) -> EditResult<(usize, usize)> {
        for (ti, t) in self.tracks.iter().enumerate() {
            if let Some(ci) = t.clips.iter().position(|c| c.id == clip) {
                return Ok((ti, ci));
            }
        }
        Err(EditError::ClipNotFound(clip))
    }

    pub fn clip(&self, id: ClipId) -> EditResult<&Clip> {
        let (t, c) = self.locate(id)?;
        Ok(&self.tracks[t].clips[c])
    }

    /// Track that currently holds `clip`.
    pub fn clip_track(&self, clip: ClipId) -> EditResult<TrackId> {
        let (t, _) = self.locate(clip)?;
        Ok(self.tracks[t].id)
    }

    /// All clips covering `frame`, top track first, as `(track index, clip)`.
    pub fn clips_at(&self, frame: Frame) -> Vec<(usize, &Clip)> {
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.clips.iter().find(|c| c.contains(frame)).map(|c| (i, c)))
            .collect()
    }

    /// Length of the media in project frames (`None` = unlimited, images).
    pub fn media_frames(&self, media: MediaId) -> EditResult<Option<Frame>> {
        let m = self.media(media)?;
        Ok(match m.info.kind {
            MediaKind::Image => None,
            _ => Some(self.frame_rate.whole_frames_in(m.info.duration_seconds.unwrap_or(0.0))),
        })
    }

    /// Returns the clip on `track` overlapping `[start, end)`, ignoring
    /// `ignore`.
    fn find_overlap(&self, track: usize, start: Frame, end: Frame, ignore: Option<ClipId>) -> Option<ClipId> {
        self.tracks[track]
            .clips
            .iter()
            .filter(|c| Some(c.id) != ignore)
            .find(|c| c.start < end && start < c.end())
            .map(|c| c.id)
    }

    /// True if `[start, end)` is empty on `track`.
    pub fn is_range_free(&self, track: TrackId, start: Frame, end: Frame, ignore: Option<ClipId>) -> EditResult<bool> {
        let ti = self.track_index(track)?;
        Ok(self.find_overlap(ti, start, end, ignore).is_none())
    }

    /// All clip edges on all tracks (plus frame 0), optionally excluding one
    /// clip. Sorted and deduplicated. Used for magnetic snapping in the UI.
    pub fn snap_points(&self, exclude: Option<ClipId>) -> Vec<Frame> {
        let mut pts = vec![0];
        for t in &self.tracks {
            for c in t.clips.iter().filter(|c| Some(c.id) != exclude) {
                pts.push(c.start);
                pts.push(c.end());
            }
        }
        pts.sort_unstable();
        pts.dedup();
        pts
    }

    // ------------------------------------------------------------------
    // Media & tracks
    // ------------------------------------------------------------------

    /// Registers a probed media file and returns its id.
    pub fn add_media(&mut self, info: MediaInfo) -> MediaId {
        let id = MediaId(self.alloc_id());
        let name = info
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("media {id}"));
        self.media.push(Media { id, name, info, proxy: None });
        id
    }

    /// Inserts a track at `index` (default: bottom) and returns its id.
    pub fn add_track(&mut self, name: Option<String>, index: Option<usize>) -> TrackId {
        let id = TrackId(self.alloc_id());
        let name = name.unwrap_or_else(|| format!("Track {}", self.tracks.len() + 1));
        let index = index.unwrap_or(self.tracks.len()).min(self.tracks.len());
        self.tracks.insert(index, Track { id, name, muted: false, hidden: false, clips: Vec::new() });
        id
    }

    /// Removes a track and all its clips.
    pub fn remove_track(&mut self, id: TrackId) -> EditResult<()> {
        let i = self.track_index(id)?;
        self.tracks.remove(i);
        Ok(())
    }

    /// Moves a track to a new index (reorders compositing layers).
    pub fn move_track(&mut self, id: TrackId, new_index: usize) -> EditResult<()> {
        let i = self.track_index(id)?;
        let t = self.tracks.remove(i);
        let new_index = new_index.min(self.tracks.len());
        self.tracks.insert(new_index, t);
        Ok(())
    }

    pub fn set_track_muted(&mut self, id: TrackId, muted: bool) -> EditResult<()> {
        self.track_mut(id)?.muted = muted;
        Ok(())
    }

    /// Attaches (or with `None` detaches) a proxy to a video media item.
    pub fn set_media_proxy(&mut self, media: MediaId, proxy: Option<Proxy>) -> EditResult<()> {
        let m = self.media.iter_mut().find(|m| m.id == media).ok_or(EditError::MediaNotFound(media))?;
        if proxy.is_some() && m.info.kind != MediaKind::Video {
            return Err(EditError::Invalid(format!("media {media} is not a video; only videos have proxies")));
        }
        if let Some(p) = &proxy {
            if p.width == 0 || p.height == 0 {
                return Err(EditError::Invalid("proxy size must be positive".into()));
            }
        }
        m.proxy = proxy;
        Ok(())
    }

    pub fn set_track_hidden(&mut self, id: TrackId, hidden: bool) -> EditResult<()> {
        self.track_mut(id)?.hidden = hidden;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Clips
    // ------------------------------------------------------------------

    fn insert_sorted(track: &mut Track, clip: Clip) {
        let pos = track.clips.partition_point(|c| c.start < clip.start);
        track.clips.insert(pos, clip);
    }

    /// Places `media` on `track` at `start`. `duration` defaults to the whole
    /// source (or [`DEFAULT_IMAGE_SECONDS`] for images) and is clamped to the
    /// source length. A video with audio becomes a single linked clip.
    pub fn add_clip(&mut self, track: TrackId, media: MediaId, start: Frame, duration: Option<Frame>) -> EditResult<ClipId> {
        self.add_clip_from(track, media, start, 0, duration)
    }

    /// Like [`add_clip`](Self::add_clip) but starting `source_in` frames into
    /// the source.
    pub fn add_clip_from(
        &mut self,
        track: TrackId,
        media: MediaId,
        start: Frame,
        source_in: Frame,
        duration: Option<Frame>,
    ) -> EditResult<ClipId> {
        let ti = self.track_index(track)?;
        let m = self.media(media)?.clone();
        let available = self.media_frames(media)?;
        if start < 0 {
            return Err(EditError::NegativeStart);
        }
        let (kind, linked_audio) = match m.info.kind {
            MediaKind::Video => (ClipKind::Video, m.info.has_audio),
            MediaKind::Audio => (ClipKind::Audio, false),
            MediaKind::Image => (ClipKind::Image, false),
        };
        let source_in = if kind == ClipKind::Image { 0 } else { source_in.max(0) };
        let duration = match (duration, available) {
            (Some(d), Some(avail)) => {
                if source_in + d > avail {
                    return Err(EditError::OutOfSource { available: avail - source_in });
                }
                d
            }
            (Some(d), None) => d,
            (None, Some(avail)) => avail - source_in,
            (None, None) => self.frame_rate.seconds_to_frame_round(DEFAULT_IMAGE_SECONDS).max(1),
        };
        if duration < 1 {
            return Err(if available == Some(0) { EditError::EmptyMedia } else { EditError::EmptyClip });
        }
        if let Some(o) = self.find_overlap(ti, start, start + duration, None) {
            return Err(EditError::Overlap(o));
        }
        let id = ClipId(self.alloc_id());
        let clip = Clip { id, media, kind, name: m.name.clone(), start, duration, source_in, linked_audio };
        Self::insert_sorted(&mut self.tracks[ti], clip);
        Ok(id)
    }

    /// Appends `media` after the last clip of `track`.
    pub fn append_clip(&mut self, track: TrackId, media: MediaId) -> EditResult<ClipId> {
        let start = self.track(track)?.end();
        self.add_clip(track, media, start, None)
    }

    /// Removes a clip, leaving a gap.
    pub fn delete_clip(&mut self, clip: ClipId) -> EditResult<Clip> {
        let (t, c) = self.locate(clip)?;
        Ok(self.tracks[t].clips.remove(c))
    }

    /// Moves a clip to `new_start` on `track` (which may be its current
    /// track). Fails on overlap.
    pub fn move_clip(&mut self, clip: ClipId, track: TrackId, new_start: Frame) -> EditResult<()> {
        let (ti, ci) = self.locate(clip)?;
        let target = self.track_index(track)?;
        if new_start < 0 {
            return Err(EditError::NegativeStart);
        }
        let dur = self.tracks[ti].clips[ci].duration;
        if let Some(o) = self.find_overlap(target, new_start, new_start + dur, Some(clip)) {
            return Err(EditError::Overlap(o));
        }
        let mut c = self.tracks[ti].clips.remove(ci);
        c.start = new_start;
        Self::insert_sorted(&mut self.tracks[target], c);
        Ok(())
    }

    /// Moves the clip's left edge to `new_start`, keeping its right edge
    /// fixed (the source in-point moves with it).
    pub fn trim_start(&mut self, clip: ClipId, new_start: Frame) -> EditResult<()> {
        let (ti, ci) = self.locate(clip)?;
        let c = self.tracks[ti].clips[ci].clone();
        if new_start < 0 {
            return Err(EditError::NegativeStart);
        }
        if new_start >= c.end() {
            return Err(EditError::EmptyClip);
        }
        let delta = new_start - c.start;
        let new_in = if c.kind == ClipKind::Image { 0 } else { c.source_in + delta };
        if new_in < 0 {
            return Err(EditError::OutOfSource { available: c.source_in });
        }
        if let Some(o) = self.find_overlap(ti, new_start, c.end(), Some(clip)) {
            return Err(EditError::Overlap(o));
        }
        let c = &mut self.tracks[ti].clips[ci];
        c.start = new_start;
        c.duration -= delta;
        c.source_in = new_in;
        Ok(())
    }

    /// Moves the clip's right edge to `new_end` (exclusive), keeping its
    /// start fixed.
    pub fn trim_end(&mut self, clip: ClipId, new_end: Frame) -> EditResult<()> {
        let (ti, ci) = self.locate(clip)?;
        let c = self.tracks[ti].clips[ci].clone();
        let new_dur = new_end - c.start;
        if new_dur < 1 {
            return Err(EditError::EmptyClip);
        }
        if let Some(avail) = self.media_frames(c.media)?
            && c.source_in + new_dur > avail
        {
            return Err(EditError::OutOfSource { available: avail - c.source_in });
        }
        if let Some(o) = self.find_overlap(ti, c.start, new_end, Some(clip)) {
            return Err(EditError::Overlap(o));
        }
        self.tracks[ti].clips[ci].duration = new_dur;
        Ok(())
    }

    /// Sets a clip's duration (equivalent to `trim_end(start + duration)`).
    pub fn set_duration(&mut self, clip: ClipId, duration: Frame) -> EditResult<()> {
        let start = self.clip(clip)?.start;
        self.trim_end(clip, start + duration)
    }

    /// Splits a clip at timeline frame `at`, which must be strictly inside
    /// it. Returns `(left, right)`; `left` keeps the original id.
    pub fn split_clip(&mut self, clip: ClipId, at: Frame) -> EditResult<(ClipId, ClipId)> {
        let (ti, ci) = self.locate(clip)?;
        let c = self.tracks[ti].clips[ci].clone();
        if at <= c.start || at >= c.end() {
            return Err(EditError::BadSplitPoint(at));
        }
        let new_id = ClipId(self.alloc_id());
        let left_len = at - c.start;
        let mut right = c.clone();
        right.id = new_id;
        right.start = at;
        right.duration = c.duration - left_len;
        if c.kind != ClipKind::Image {
            right.source_in = c.source_in + left_len;
        }
        self.tracks[ti].clips[ci].duration = left_len;
        self.tracks[ti].clips.insert(ci + 1, right);
        Ok((clip, new_id))
    }

    /// Splits a linked video clip into a video-only clip and an independent
    /// audio clip covering exactly the same frames (so they stay in sync).
    /// The audio goes on the track directly below if that range is free,
    /// otherwise on a newly inserted track below. Returns the audio clip id.
    pub fn separate_audio(&mut self, clip: ClipId) -> EditResult<ClipId> {
        let (ti, ci) = self.locate(clip)?;
        let c = self.tracks[ti].clips[ci].clone();
        if c.kind != ClipKind::Video || !c.linked_audio {
            return Err(EditError::NotLinked(clip));
        }
        let below_free = self
            .tracks
            .get(ti + 1)
            .map(|_| self.find_overlap(ti + 1, c.start, c.end(), None).is_none())
            .unwrap_or(false);
        let audio_track = if below_free {
            ti + 1
        } else {
            let n = self.tracks.len() + 1;
            self.add_track(Some(format!("Audio {n}")), Some(ti + 1));
            ti + 1
        };
        let id = ClipId(self.alloc_id());
        let audio = Clip {
            id,
            media: c.media,
            kind: ClipKind::Audio,
            name: format!("{} (audio)", c.name),
            start: c.start,
            duration: c.duration,
            source_in: c.source_in,
            linked_audio: false,
        };
        self.tracks[ti].clips[ci].linked_audio = false;
        Self::insert_sorted(&mut self.tracks[audio_track], audio);
        Ok(id)
    }

    // ------------------------------------------------------------------
    // Gaps
    // ------------------------------------------------------------------

    /// All gaps on a track, left to right.
    pub fn gaps(&self, track: TrackId) -> EditResult<Vec<Gap>> {
        let t = self.track(track)?;
        let mut out = Vec::new();
        let mut cursor = 0;
        for c in &t.clips {
            if c.start > cursor {
                out.push(Gap { track, start: cursor, end: c.start });
            }
            cursor = cursor.max(c.end());
        }
        Ok(out)
    }

    /// All gaps on all tracks.
    pub fn all_gaps(&self) -> Vec<Gap> {
        self.tracks.iter().flat_map(|t| self.gaps(t.id).unwrap_or_default()).collect()
    }

    /// The gap on `track` containing `frame`, if any.
    pub fn gap_at(&self, track: TrackId, frame: Frame) -> EditResult<Option<Gap>> {
        Ok(self.gaps(track)?.into_iter().find(|g| g.contains(frame)))
    }

    /// Closes the gap containing `frame` on `track` by shifting every later
    /// clip on that track left by the gap's length. Other tracks are not
    /// touched. Returns the removed gap.
    pub fn delete_gap(&mut self, track: TrackId, frame: Frame) -> EditResult<Gap> {
        let gap = self.gap_at(track, frame)?.ok_or(EditError::NoGap { track, frame })?;
        let len = gap.len();
        for c in self.track_mut(track)?.clips.iter_mut().filter(|c| c.start >= gap.end) {
            c.start -= len;
        }
        Ok(gap)
    }

    /// Packs every clip on `track` tightly from frame 0, preserving order
    /// and durations. Returns the number of gaps removed.
    pub fn delete_all_gaps_in_track(&mut self, track: TrackId) -> EditResult<usize> {
        let n = self.gaps(track)?.len();
        let mut cursor = 0;
        for c in self.track_mut(track)?.clips.iter_mut() {
            c.start = cursor;
            cursor += c.duration;
        }
        Ok(n)
    }

    /// Removes every gap on every track. Returns the number removed.
    pub fn delete_all_gaps(&mut self) -> usize {
        let ids: Vec<TrackId> = self.tracks.iter().map(|t| t.id).collect();
        ids.into_iter().map(|id| self.delete_all_gaps_in_track(id).unwrap_or(0)).sum()
    }

    /// Checks all structural invariants. Used by tests and after loading a
    /// project file.
    pub fn validate(&self) -> EditResult<()> {
        if self.frame_rate.num == 0 || self.frame_rate.den == 0 {
            return Err(EditError::Invalid("frame rate must be positive".into()));
        }
        fn unique<I: Iterator<Item = u64>>(what: &str, ids: I) -> EditResult<()> {
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if !seen.insert(id) {
                    return Err(EditError::Invalid(format!("duplicate {what} id {id}")));
                }
            }
            Ok(())
        }
        unique("media", self.media.iter().map(|m| m.id.0))?;
        unique("track", self.tracks.iter().map(|t| t.id.0))?;
        unique("clip", self.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id.0)))?;
        for t in &self.tracks {
            for w in t.clips.windows(2) {
                if w[1].start < w[0].end() {
                    return Err(EditError::Overlap(w[1].id));
                }
            }
            for c in &t.clips {
                if c.start < 0 {
                    return Err(EditError::NegativeStart);
                }
                if c.duration < 1 {
                    return Err(EditError::EmptyClip);
                }
                if let Some(avail) = self.media_frames(c.media)?
                    && (c.source_in < 0 || c.source_in + c.duration > avail)
                {
                    return Err(EditError::OutOfSource { available: avail });
                }
            }
        }
        Ok(())
    }
}
