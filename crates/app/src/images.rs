//! Cache of GPU images (`gpui::RenderImage`) for decoded media frames.
//!
//! Frames from the `media` crate are `Arc<VideoFrame>` in BGRA8 straight
//! alpha, which is what `RenderImage` expects. Creating a `RenderImage`
//! copies the pixels and uploads them to the sprite atlas on first paint, so
//! we key the cache by the `Arc` pointer (validated through a `Weak`) and
//! reuse it across renders. Entries not used for a while are removed from
//! the atlas with `drop_image`, otherwise every played frame would leak GPU
//! memory.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use gpui::{App, RenderImage, Window};
use media::VideoFrame;
use smallvec::smallvec;

struct Entry {
    weak: Weak<VideoFrame>,
    image: Arc<RenderImage>,
    last_used: u64,
    keep: u64,
}

/// How many renders an unused image survives.
pub const KEEP_PREVIEW: u64 = 2;
pub const KEEP_THUMB: u64 = 240;
const MAX_ENTRIES: usize = 1500;

#[derive(Default)]
pub struct ImageCache {
    map: HashMap<usize, Entry>,
    generation: u64,
    /// Images replaced in the map that still need to leave the atlas.
    orphans: Vec<Arc<RenderImage>>,
}

impl ImageCache {
    /// Called once per render, before any `get`: advances the generation and
    /// evicts stale images from the GPU atlas.
    pub fn begin_frame(&mut self, window: &mut Window, cx: &mut App) {
        self.generation += 1;
        let generation = self.generation;
        let mut evict: Vec<usize> = self
            .map
            .iter()
            .filter(|(_, e)| {
                e.weak.strong_count() == 0 || generation.saturating_sub(e.last_used) > e.keep
            })
            .map(|(k, _)| *k)
            .collect();
        if self.map.len() - evict.len() > MAX_ENTRIES {
            let mut rest: Vec<(usize, u64)> = self
                .map
                .iter()
                .filter(|(k, _)| !evict.contains(k))
                .map(|(k, e)| (*k, e.last_used))
                .collect();
            rest.sort_by_key(|(_, used)| *used);
            let extra = rest.len() - MAX_ENTRIES;
            evict.extend(rest.into_iter().take(extra).map(|(k, _)| k));
        }
        for image in self.orphans.drain(..) {
            cx.drop_image(image, Some(window));
        }
        for k in evict {
            if let Some(e) = self.map.remove(&k) {
                cx.drop_image(e.image, Some(window));
            }
        }
    }

    /// GPU image for `frame`, created on first use.
    pub fn get(&mut self, frame: &Arc<VideoFrame>, keep: u64) -> Arc<RenderImage> {
        let key = Arc::as_ptr(frame) as usize;
        let generation = self.generation;
        if let Some(e) = self.map.get_mut(&key) {
            if e.weak.upgrade().is_some_and(|f| Arc::ptr_eq(&f, frame)) {
                e.last_used = generation;
                e.keep = e.keep.max(keep);
                return e.image.clone();
            }
        }
        let image = Arc::new(RenderImage::new(smallvec![image::Frame::new(
            frame.image.clone()
        )]));
        // A stale entry under the same key (pointer reused): its texture is
        // released at the next `begin_frame`.
        if let Some(old) = self.map.insert(
            key,
            Entry {
                weak: Arc::downgrade(frame),
                image: image.clone(),
                last_used: generation,
                keep,
            },
        ) {
            self.orphans.push(old.image);
        }
        image
    }
}
