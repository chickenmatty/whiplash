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

use crate::color::ColorCorrection;
use crate::model::*;
use crate::time::{Frame, FrameRate};

fn yes() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

/// Validates a correction and turns an identity one into `None`.
fn check_color(color: Option<ColorCorrection>) -> EditResult<Option<ColorCorrection>> {
    match color {
        Some(c) => {
            c.validate().map_err(EditError::Invalid)?;
            Ok((!c.is_identity()).then_some(c))
        }
        None => Ok(None),
    }
}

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
    /// Whether preview and thumbnails decode proxies where they exist.
    /// Turning it off keeps the proxies attached and on disk. Exports never
    /// use proxies either way.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub use_proxies: bool,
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
        Self { frame_rate, width, height, encoding: Default::default(), use_proxies: true, media: Vec::new(), tracks: Vec::new(), next_id: 1 }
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
            MediaKind::Image | MediaKind::Adjustment => None,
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
        self.media.push(Media { id, name, info, proxy: None, color: None });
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

    /// Turns proxy playback on or off for the whole project, without
    /// touching the attached proxies.
    pub fn set_use_proxies(&mut self, enabled: bool) {
        self.use_proxies = enabled;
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
            MediaKind::Adjustment => (ClipKind::Adjustment, false),
        };
        let source_in = if kind.is_timeless() { 0 } else { source_in.max(0) };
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
        let clip = Clip { id, media, kind, name: m.name.clone(), start, duration, source_in, linked_audio, color: None };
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
        let new_in = if c.kind.is_timeless() { 0 } else { c.source_in + delta };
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
        if !c.kind.is_timeless() {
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
            color: None,
        };
        self.tracks[ti].clips[ci].linked_audio = false;
        Self::insert_sorted(&mut self.tracks[audio_track], audio);
        Ok(id)
    }

    /// Places a copy of `clip` (same media, kind and source window) at
    /// `start` on `track`. Fails on overlap. Returns the new clip's id.
    pub fn duplicate_clip(&mut self, clip: ClipId, track: TrackId, start: Frame) -> EditResult<ClipId> {
        let mut c = self.clip(clip)?.clone();
        let ti = self.track_index(track)?;
        if start < 0 {
            return Err(EditError::NegativeStart);
        }
        if let Some(o) = self.find_overlap(ti, start, start + c.duration, None) {
            return Err(EditError::Overlap(o));
        }
        c.id = ClipId(self.alloc_id());
        c.start = start;
        let id = c.id;
        Self::insert_sorted(&mut self.tracks[ti], c);
        Ok(id)
    }

    /// Empties `[start, end)` on `track`: clips inside it are removed, clips
    /// crossing an edge are trimmed back to it, and a clip spanning the whole
    /// range is split around it. Returns the number of clips touched.
    pub fn clear_range(&mut self, track: TrackId, start: Frame, end: Frame) -> EditResult<usize> {
        let ti = self.track_index(track)?;
        if start >= end {
            return Ok(0);
        }
        let old = std::mem::take(&mut self.tracks[ti].clips);
        let mut out = Vec::with_capacity(old.len() + 1);
        let mut touched = 0;
        for c in old {
            if c.end() <= start || c.start >= end {
                out.push(c);
                continue;
            }
            touched += 1;
            if c.start < start {
                let mut left = c.clone();
                left.duration = start - c.start;
                out.push(left);
            }
            if c.end() > end {
                let mut right = c.clone();
                if c.start < start {
                    right.id = ClipId(self.alloc_id());
                }
                let cut = end - c.start;
                right.start = end;
                right.duration = c.duration - cut;
                if !c.kind.is_timeless() {
                    right.source_in = c.source_in + cut;
                }
                out.push(right);
            }
        }
        self.tracks[ti].clips = out;
        Ok(touched)
    }

    /// Checks that a clipboard clip can be recreated from its media.
    fn check_template(&self, t: &ClipTemplate) -> EditResult<()> {
        let m = self.media(t.media)?;
        let ok = match t.kind {
            ClipKind::Video => m.info.kind == MediaKind::Video && (!t.linked_audio || m.info.has_audio),
            ClipKind::Audio => m.info.kind != MediaKind::Image && m.info.has_audio && !t.linked_audio,
            ClipKind::Image => m.info.kind == MediaKind::Image && !t.linked_audio && t.source_in == 0,
            ClipKind::Adjustment => m.info.kind == MediaKind::Adjustment && !t.linked_audio && t.source_in == 0,
        };
        if let Some(cc) = &t.color {
            cc.validate().map_err(EditError::Invalid)?;
        }
        if !ok {
            return Err(EditError::Invalid(format!("media {} cannot back a {:?} clip", t.media, t.kind)));
        }
        if t.offset < 0 {
            return Err(EditError::NegativeStart);
        }
        if t.duration < 1 {
            return Err(EditError::EmptyClip);
        }
        if let Some(avail) = self.media_frames(t.media)?
            && (t.source_in < 0 || t.source_in + t.duration > avail)
        {
            return Err(EditError::OutOfSource { available: (avail - t.source_in.max(0)).max(0) });
        }
        Ok(())
    }

    /// Pastes clipboard clips with their first frame at `start`. Each lands
    /// on the track `track_offset` below `track` (missing tracks are added
    /// at the bottom) and overwrites whatever it covers (see
    /// [`clear_range`](Self::clear_range)). All or nothing. Returns the new
    /// clip ids in template order.
    pub fn paste_clips(&mut self, track: TrackId, start: Frame, clips: &[ClipTemplate]) -> EditResult<Vec<ClipId>> {
        let base = self.track_index(track)?;
        if clips.is_empty() {
            return Err(EditError::Invalid("nothing to paste".into()));
        }
        if start < 0 {
            return Err(EditError::NegativeStart);
        }
        for t in clips {
            self.check_template(t)?;
        }
        for (i, a) in clips.iter().enumerate() {
            for b in &clips[i + 1..] {
                if a.track_offset == b.track_offset && a.offset < b.offset + b.duration && b.offset < a.offset + a.duration {
                    return Err(EditError::Invalid("pasted clips overlap each other".into()));
                }
            }
        }
        let mut scratch = self.clone();
        let needed = base + clips.iter().map(|t| t.track_offset).max().unwrap_or(0) + 1;
        while scratch.tracks.len() < needed {
            scratch.add_track(None, None);
        }
        let mut ids = Vec::with_capacity(clips.len());
        for t in clips {
            let ti = base + t.track_offset;
            let s = start + t.offset;
            let track_id = scratch.tracks[ti].id;
            scratch.clear_range(track_id, s, s + t.duration)?;
            let id = ClipId(scratch.alloc_id());
            let clip = Clip {
                id,
                media: t.media,
                kind: t.kind,
                name: t.name.clone(),
                start: s,
                duration: t.duration,
                source_in: t.source_in,
                linked_audio: t.linked_audio,
                color: t.color.clone(),
            };
            Self::insert_sorted(&mut scratch.tracks[ti], clip);
            ids.push(id);
        }
        scratch.validate()?;
        *self = scratch;
        Ok(ids)
    }

    // ------------------------------------------------------------------
    // Colour
    // ------------------------------------------------------------------

    /// Sets (or with `None` / an identity correction removes) a clip's
    /// colour correction. Only pictures and adjustment layers have one.
    pub fn set_clip_color(&mut self, clip: ClipId, color: Option<ColorCorrection>) -> EditResult<()> {
        let (ti, ci) = self.locate(clip)?;
        let color = check_color(color)?;
        let c = &self.tracks[ti].clips[ci];
        if color.is_some() && !c.can_grade() {
            return Err(EditError::Invalid(format!("clip {clip} has no picture to colour correct")));
        }
        self.tracks[ti].clips[ci].color = color;
        Ok(())
    }

    /// Sets (or removes) the colour correction of a video or image source,
    /// which applies to every clip of it.
    pub fn set_media_color(&mut self, media: MediaId, color: Option<ColorCorrection>) -> EditResult<()> {
        let color = check_color(color)?;
        let m = self.media.iter_mut().find(|m| m.id == media).ok_or(EditError::MediaNotFound(media))?;
        if color.is_some() && !matches!(m.info.kind, MediaKind::Video | MediaKind::Image) {
            return Err(EditError::Invalid(format!("media {media} has no picture to colour correct")));
        }
        m.color = color;
        Ok(())
    }

    /// The project's adjustment-layer media item, if one exists.
    pub fn adjustment_media(&self) -> Option<MediaId> {
        self.media.iter().find(|m| m.info.kind == MediaKind::Adjustment).map(|m| m.id)
    }

    /// Adds an adjustment layer at `start` (default length
    /// [`DEFAULT_IMAGE_SECONDS`]). It goes on `track` if given (failing on
    /// overlap), otherwise on a new track inserted at `index` (default 0,
    /// the top). Creates the adjustment media item on first use.
    pub fn add_adjustment_layer(
        &mut self,
        track: Option<TrackId>,
        index: Option<usize>,
        start: Frame,
        duration: Option<Frame>,
        color: Option<ColorCorrection>,
    ) -> EditResult<ClipId> {
        let color = check_color(color)?;
        let mut scratch = self.clone();
        let media = match scratch.adjustment_media() {
            Some(m) => m,
            None => {
                let id = MediaId(scratch.alloc_id());
                scratch.media.push(Media {
                    id,
                    name: "Adjustment Layer".into(),
                    info: MediaInfo {
                        path: Default::default(),
                        kind: MediaKind::Adjustment,
                        duration_seconds: None,
                        has_video: false,
                        has_audio: false,
                        width: 0,
                        height: 0,
                        source_fps: None,
                        has_alpha: false,
                    },
                    proxy: None,
                    color: None,
                });
                id
            }
        };
        let track = match track {
            Some(t) => {
                scratch.track_index(t)?;
                t
            }
            None => {
                let n = scratch.tracks.iter().filter(|t| t.name.starts_with("Adjustment")).count() + 1;
                scratch.add_track(Some(format!("Adjustment {n}")), Some(index.unwrap_or(0)))
            }
        };
        let clip = scratch.add_clip(track, media, start, duration)?;
        let (ti, ci) = scratch.locate(clip)?;
        scratch.tracks[ti].clips[ci].color = color;
        *self = scratch;
        Ok(clip)
    }

    /// The corrections that apply to the picture of `clip` (on the track at
    /// `track_index`) at timeline `frame`, innermost first: the media's,
    /// the clip's own, then every adjustment layer covering `frame` on a
    /// visible track above, nearest first. Identity corrections are left
    /// out, so an empty list means "untouched".
    pub fn grades_at<'a>(&'a self, track_index: usize, clip: &'a Clip, frame: Frame) -> Vec<&'a ColorCorrection> {
        let mut out = Vec::new();
        if !clip.has_picture() {
            return out;
        }
        if let Some(cc) = self.media(clip.media).ok().and_then(|m| m.color.as_ref()).filter(|c| !c.is_identity()) {
            out.push(cc);
        }
        out.extend(clip.grade());
        for t in self.tracks[..track_index.min(self.tracks.len())].iter().rev().filter(|t| !t.hidden) {
            if let Some(cc) = t
                .clips
                .iter()
                .find(|c| c.kind == ClipKind::Adjustment && c.contains(frame))
                .and_then(|c| c.grade())
            {
                out.push(cc);
            }
        }
        out
    }

    /// [`grades_at`](Self::grades_at) over `[lo, hi)`: consecutive runs of
    /// frames with the same corrections, as `(start, end, corrections)`.
    /// The runs tile `[lo, hi)`.
    pub fn grade_runs<'a>(&'a self, track_index: usize, clip: &'a Clip, lo: Frame, hi: Frame) -> Vec<(Frame, Frame, Vec<&'a ColorCorrection>)> {
        let mut cuts: Vec<Frame> = vec![lo, hi];
        for t in self.tracks[..track_index.min(self.tracks.len())].iter().filter(|t| !t.hidden) {
            for c in t.clips.iter().filter(|c| c.kind == ClipKind::Adjustment) {
                cuts.extend([c.start, c.end()].into_iter().filter(|f| *f > lo && *f < hi));
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out: Vec<(Frame, Frame, Vec<&'a ColorCorrection>)> = Vec::new();
        for w in cuts.windows(2) {
            let grades = self.grades_at(track_index, clip, w[0]);
            match out.last_mut() {
                Some(last) if last.2 == grades => last.1 = w[1],
                _ => out.push((w[0], w[1], grades)),
            }
        }
        out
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
        for m in &self.media {
            if let Some(cc) = &m.color {
                cc.validate().map_err(|e| EditError::Invalid(format!("media {}: {e}", m.id)))?;
            }
        }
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
                if let Some(cc) = &c.color {
                    cc.validate().map_err(|e| EditError::Invalid(format!("clip {}: {e}", c.id)))?;
                }
                if (c.kind == ClipKind::Adjustment) != (self.media(c.media)?.info.kind == MediaKind::Adjustment) {
                    return Err(EditError::Invalid(format!("clip {} and its media disagree about being an adjustment layer", c.id)));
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
