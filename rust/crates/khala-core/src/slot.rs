//! Single-value handoff where only the latest value matters.
//!
//! Ports `src/lastwriterwinsslot.h`. The ranker writes result updates; the
//! UI takes the latest. Intermediate values may be lost, which is intended.
//! The C++ is lock-free with an atomic pointer; a mutex is fine here: both
//! sides hold it for a pointer swap only.

use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Debug, Default)]
pub struct LastWriterWins<T> {
    latest: Mutex<Option<T>>,
}

impl<T> LastWriterWins<T> {
    pub fn new() -> Self {
        Self {
            latest: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<T>> {
        // Only a swap happens under the lock; recover if something panicked
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces any value not yet taken.
    pub fn write(&self, value: T) {
        // Drop the replaced value outside the lock
        let old = self.lock().replace(value);
        drop(old);
    }

    /// Takes the latest value, leaving the slot empty until the next write.
    pub fn take(&self) -> Option<T> {
        self.lock().take()
    }

    pub fn has_value(&self) -> bool {
        self.lock().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_write_wins_and_take_empties() {
        let slot = LastWriterWins::new();
        assert!(!slot.has_value());
        assert_eq!(slot.take(), None);
        slot.write(1);
        slot.write(2);
        assert!(slot.has_value());
        assert_eq!(slot.take(), Some(2));
        assert_eq!(slot.take(), None);
    }

    #[test]
    fn concurrent_writer_and_reader() {
        let slot = std::sync::Arc::new(LastWriterWins::new());
        let writer = {
            let slot = slot.clone();
            std::thread::spawn(move || {
                for i in 0..10_000u32 {
                    slot.write(i);
                }
            })
        };
        let mut last = None;
        while !writer.is_finished() || slot.has_value() {
            if let Some(v) = slot.take() {
                // Values only ever increase: no stale value reappears
                assert!(last.is_none_or(|l| v > l));
                last = Some(v);
            }
        }
        writer.join().unwrap();
        assert_eq!(last, Some(9_999));
    }
}
