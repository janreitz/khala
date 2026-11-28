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
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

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

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Nothing panics while holding the lock; recover if something does.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a chunk and wakes waiters. Empty chunks are ignored.
    pub fn add_chunk(&self, chunk: PackedStrings) {
        if chunk.is_empty() {
            return;
        }
        let chunk = Arc::new(chunk);
        {
            let mut inner = self.lock();
            inner.total_files += chunk.len();
            inner.chunks.push(chunk);
        }
        self.changed.notify_all();
    }

    /// Marks the scan as complete and wakes waiters.
    pub fn mark_scan_complete(&self) {
        self.lock().scan_complete = true;
        self.changed.notify_all();
    }

    pub fn is_scan_complete(&self) -> bool {
        self.lock().scan_complete
    }

    pub fn available_chunks(&self) -> usize {
        self.lock().chunks.len()
    }

    pub fn total_files(&self) -> usize {
        self.lock().total_files
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Brings `snapshot` up to date. Within a generation, only chunks added
    /// since the last refresh are appended; across generations it's rebuilt.
    pub fn refresh(&self, snapshot: &mut IndexSnapshot) {
        let inner = self.lock();
        if snapshot.generation == inner.generation {
            let known = snapshot.chunks.len();
            snapshot.chunks.extend_from_slice(&inner.chunks[known..]);
        } else {
            snapshot.chunks.clone_from(&inner.chunks);
            snapshot.generation = inner.generation;
        }
        snapshot.scan_complete = inner.scan_complete;
        snapshot.total_files = inner.total_files;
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
        let guard = self.lock();
        let _guard = self
            .changed
            .wait_while(guard, |inner| {
                inner.chunks.len() <= known_chunks
                    && !inner.scan_complete
                    && inner.generation == known_generation
                    && !interrupted()
            })
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Blocks until the index differs from what the caller last saw (chunk
    /// count, generation or scan state, typically from an [`IndexSnapshot`])
    /// or `interrupted` returns true. Unlike [`Self::wait_for_changes`] this
    /// also sleeps once the scan is complete, and wakes when a reload
    /// (`clear`) starts a new scan, so the ranker can always wait here.
    /// Whoever makes `interrupted` true must call [`Self::wake_waiters`].
    pub fn wait_for_change(
        &self,
        known_chunks: usize,
        known_generation: u64,
        known_scan_complete: bool,
        interrupted: &dyn Fn() -> bool,
    ) {
        let guard = self.lock();
        let _guard = self
            .changed
            .wait_while(guard, |inner| {
                inner.chunks.len() == known_chunks
                    && inner.generation == known_generation
                    && inner.scan_complete == known_scan_complete
                    && !interrupted()
            })
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Wakes all waiters so they re-check their condition. Takes the lock
    /// before notifying, so a condition set before calling this can't be
    /// missed between a waiter's check and it going to sleep.
    pub fn wake_waiters(&self) {
        // The waiter evaluates `interrupted` under the lock. Acquiring the
        // lock here orders us after any such check that missed the flag: that
        // waiter is then already asleep and receives the notification.
        drop(self.lock());
        self.changed.notify_all();
    }

    /// Removes all chunks, resets the scan state, bumps the generation and
    /// wakes waiters.
    pub fn clear(&self) {
        {
            let mut inner = self.lock();
            inner.chunks.clear();
            inner.total_files = 0;
            inner.scan_complete = false;
            inner.generation += 1;
        }
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    fn chunk(items: &[&str]) -> PackedStrings {
        let mut p = PackedStrings::new();
        for s in items {
            p.push(s.as_bytes());
        }
        p
    }

    /// Runs `f` on a thread and fails the test if it doesn't finish in time.
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("operation did not finish (hang / lost wake-up)")
    }

    #[test]
    fn add_chunk_counts_and_ignores_empty() {
        let idx = StreamingIndex::new();
        idx.add_chunk(PackedStrings::new());
        assert_eq!(idx.available_chunks(), 0);
        idx.add_chunk(chunk(&["a", "b"]));
        idx.add_chunk(chunk(&["c"]));
        assert_eq!(idx.available_chunks(), 2);
        assert_eq!(idx.total_files(), 3);
        assert!(!idx.is_scan_complete());
        idx.mark_scan_complete();
        assert!(idx.is_scan_complete());
    }

    #[test]
    fn refresh_appends_within_generation() {
        let idx = StreamingIndex::new();
        let mut snap = IndexSnapshot::default();
        idx.add_chunk(chunk(&["a"]));
        idx.refresh(&mut snap);
        assert_eq!(snap.chunks.len(), 1);
        let first = Arc::clone(&snap.chunks[0]);
        idx.add_chunk(chunk(&["b"]));
        idx.add_chunk(chunk(&["c"]));
        idx.refresh(&mut snap);
        assert_eq!(snap.chunks.len(), 3);
        assert!(Arc::ptr_eq(&first, &snap.chunks[0]));
        assert_eq!(snap.total_files, 3);
        assert!(!snap.scan_complete);
        idx.mark_scan_complete();
        idx.refresh(&mut snap);
        assert!(snap.scan_complete);
        assert_eq!(snap.chunks.len(), 3);
    }

    #[test]
    fn clear_bumps_generation_and_refresh_rebuilds() {
        let idx = StreamingIndex::new();
        let mut snap = IndexSnapshot::default();
        idx.add_chunk(chunk(&["a"]));
        idx.add_chunk(chunk(&["b"]));
        idx.mark_scan_complete();
        idx.refresh(&mut snap);
        let g0 = idx.generation();
        assert_eq!(snap.generation, g0);

        idx.clear();
        assert_eq!(idx.generation(), g0 + 1);
        assert_eq!(idx.available_chunks(), 0);
        assert_eq!(idx.total_files(), 0);
        assert!(!idx.is_scan_complete());
        // The old snapshot keeps its chunks alive
        assert_eq!(snap.chunks.len(), 2);

        idx.add_chunk(chunk(&["x"]));
        idx.refresh(&mut snap);
        assert_eq!(snap.generation, g0 + 1);
        assert_eq!(snap.chunks.len(), 1);
        assert_eq!(snap.chunks[0].get(0), b"x");
        assert!(!snap.scan_complete);
        assert_eq!(snap.total_files, 1);
    }

    #[test]
    fn wait_returns_immediately_when_condition_holds() {
        let idx = Arc::new(StreamingIndex::new());
        idx.add_chunk(chunk(&["a"]));
        let i = Arc::clone(&idx);
        within(move || i.wait_for_changes(0, 0, &|| false));
    }

    #[test]
    fn wait_wakes_on_new_chunk() {
        let idx = Arc::new(StreamingIndex::new());
        let i = Arc::clone(&idx);
        let h = thread::spawn(move || i.wait_for_changes(0, 0, &|| false));
        thread::sleep(Duration::from_millis(50));
        idx.add_chunk(chunk(&["a"]));
        within(move || h.join().unwrap());
    }

    #[test]
    fn wait_wakes_on_scan_complete() {
        let idx = Arc::new(StreamingIndex::new());
        let i = Arc::clone(&idx);
        let h = thread::spawn(move || i.wait_for_changes(0, 0, &|| false));
        thread::sleep(Duration::from_millis(50));
        idx.mark_scan_complete();
        within(move || h.join().unwrap());
    }

    #[test]
    fn wait_wakes_on_generation_change() {
        let idx = Arc::new(StreamingIndex::new());
        let i = Arc::clone(&idx);
        let h = thread::spawn(move || i.wait_for_changes(0, 0, &|| false));
        thread::sleep(Duration::from_millis(50));
        idx.clear();
        within(move || h.join().unwrap());
    }

    #[test]
    fn wait_wakes_on_interrupt() {
        let idx = Arc::new(StreamingIndex::new());
        let flag = Arc::new(AtomicBool::new(false));
        let (i, f) = (Arc::clone(&idx), Arc::clone(&flag));
        let h = thread::spawn(move || i.wait_for_changes(0, 0, &|| f.load(Ordering::SeqCst)));
        thread::sleep(Duration::from_millis(50));
        flag.store(true, Ordering::SeqCst);
        idx.wake_waiters();
        within(move || h.join().unwrap());
    }

    #[test]
    fn interrupt_is_never_lost() {
        // Hammer the set-flag + wake_waiters vs. check-then-sleep race.
        for _ in 0..300 {
            let idx = Arc::new(StreamingIndex::new());
            let flag = Arc::new(AtomicBool::new(false));
            let (i, f) = (Arc::clone(&idx), Arc::clone(&flag));
            let h = thread::spawn(move || i.wait_for_changes(0, 0, &|| f.load(Ordering::SeqCst)));
            flag.store(true, Ordering::SeqCst);
            idx.wake_waiters();
            within(move || h.join().unwrap());
        }
    }
}
