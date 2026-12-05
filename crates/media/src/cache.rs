//! A byte-bounded LRU cache of frames keyed by `(source path, index)`.
//!
//! Keys are kept in a `BTreeMap` so "closest cached frame of the same
//! source" is two range lookups. Recency is a second `BTreeMap` from a
//! monotonically increasing tick to key, so eviction is `O(log n)`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::VideoFrame;

pub type Key = (PathBuf, i64);

pub struct FrameCache {
    entries: BTreeMap<Key, (Arc<VideoFrame>, u64)>,
    recency: BTreeMap<u64, Key>,
    tick: u64,
    bytes: usize,
    capacity: usize,
}

fn cost(f: &VideoFrame) -> usize {
    f.image.as_raw().len() + 64
}

impl FrameCache {
    pub fn new(capacity_bytes: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            recency: BTreeMap::new(),
            tick: 0,
            bytes: 0,
            capacity: capacity_bytes,
        }
    }

    /// Returns the entry and marks it most recently used.
    pub fn get(&mut self, key: &Key) -> Option<Arc<VideoFrame>> {
        let (frame, tick) = self.entries.get_mut(key)?;
        self.recency.remove(tick);
        self.tick += 1;
        *tick = self.tick;
        self.recency.insert(self.tick, key.clone());
        Some(frame.clone())
    }

    pub fn contains(&self, key: &Key) -> bool {
        self.entries.contains_key(key)
    }

    /// Inserts (or replaces) an entry, then evicts least recently used
    /// entries until the cache fits its byte budget. The new entry itself is
    /// never evicted.
    pub fn insert(&mut self, key: Key, frame: Arc<VideoFrame>) {
        self.tick += 1;
        self.bytes += cost(&frame);
        if let Some((old, tick)) = self.entries.insert(key.clone(), (frame, self.tick)) {
            self.bytes -= cost(&old);
            self.recency.remove(&tick);
        }
        self.recency.insert(self.tick, key);
        while self.bytes > self.capacity && self.recency.len() > 1 {
            let (_, oldest) = self.recency.pop_first().expect("non-empty");
            if let Some((old, _)) = self.entries.remove(&oldest) {
                self.bytes -= cost(&old);
            }
        }
    }

    /// The cached entry of `path` whose index is closest to `index`.
    pub fn nearest(&self, path: &Path, index: i64) -> Option<Arc<VideoFrame>> {
        let key = (path.to_path_buf(), index);
        let after = self.entries.range(key.clone()..).next().filter(|(k, _)| k.0 == path);
        let before = self.entries.range(..key).next_back().filter(|(k, _)| k.0 == path);
        match (before, after) {
            (Some(b), Some(a)) => {
                if index - b.0.1 <= a.0.1 - index { Some(b.1.0.clone()) } else { Some(a.1.0.clone()) }
            }
            (b, a) => b.or(a).map(|(_, (f, _))| f.clone()),
        }
    }
}
