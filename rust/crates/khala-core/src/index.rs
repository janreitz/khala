//! The file index, filled by the indexer while the ranker reads it.
//!
//! Ports `src/streamingindex.{h,cpp}`. The indexer appends chunks of at most
//! [`crate::indexer::MAX_CHUNK_SIZE`] paths; chunks are immutable once added
//! and shared via `Arc`, so readers take a snapshot without copying paths.
//!
//! A generation counter is bumped by [`StreamingIndex::clear`]. Chunk indices
//! are only meaningful within one generation; anything caching chunk indices
//! (the ranker) must drop its caches when the generation changes.

use crate::packed::PackedStrings;
use std::sync::{Arc, Condvar, Mutex};

/// A consistent view of the index: the chunk list, its generation and the
/// scan state, all read under one lock. Holding the `Arc`s keeps the chunks
/// alive even if the index is cleared meanwhile.
#[derive(Debug, Clone, Default)]
pub struct IndexSnapshot {
    pub chunks: Vec<Arc<PackedStrings>>,
    pub generation: u64,
    pub scan_complete: bool,
    pub total_files: usize,
}

#[derive(Debug, Default)]
struct Inner {
    chunks: Vec<Arc<PackedStrings>>,
    generation: u64,
    scan_complete: bool,
    total_files: usize,
}

/// Shared between the indexer (writer) and the ranker (reader), typically as
/// `Arc<StreamingIndex>`.
#[derive(Debug, Default)]
pub struct StreamingIndex {
    inner: Mutex<Inner>,
    /// Signalled on new chunks, scan completion, clear, and wake_waiters()
    changed: Condvar,
}

impl StreamingIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a chunk and wakes waiters. Empty chunks are ignored.
    pub fn add_chunk(&self, chunk: PackedStrings) {
        let _ = chunk;
        todo!()
    }

    /// Marks the scan as complete and wakes waiters.
    pub fn mark_scan_complete(&self) {
        todo!()
    }

    pub fn is_scan_complete(&self) -> bool {
        todo!()
    }

    pub fn available_chunks(&self) -> usize {
        todo!()
    }

    pub fn total_files(&self) -> usize {
        todo!()
    }

    pub fn generation(&self) -> u64 {
        todo!()
    }

    /// Brings `snapshot` up to date. Within a generation, only chunks added
    /// since the last refresh are appended; across generations it's rebuilt.
    pub fn refresh(&self, snapshot: &mut IndexSnapshot) {
        let _ = snapshot;
        todo!()
    }

    /// Blocks until the index has more than `known_chunks` chunks, the scan
    /// completes, the generation differs from `known_generation`, or
    /// `interrupted` returns true. Whoever makes `interrupted` true must call
    /// [`Self::wake_waiters`] afterwards.
    pub fn wait_for_changes(
        &self,
        known_chunks: usize,
        known_generation: u64,
        interrupted: &dyn Fn() -> bool,
    ) {
        let _ = (known_chunks, known_generation, interrupted);
        todo!()
    }

    /// Wakes all waiters so they re-check their condition. Takes the lock
    /// before notifying, so a condition set before calling this can't be
    /// missed between a waiter's check and it going to sleep.
    pub fn wake_waiters(&self) {
        todo!()
    }

    /// Removes all chunks, resets the scan state, bumps the generation and
    /// wakes waiters.
    pub fn clear(&self) {
        todo!()
    }
}
