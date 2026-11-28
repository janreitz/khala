//! Single-value handoff where only the latest value matters.
//!
//! Ports `src/lastwriterwinsslot.h`. The ranker writes result updates; the
//! UI takes the latest. Intermediate values may be lost, which is intended.
//! The C++ is lock-free with an atomic pointer; a mutex is fine here: both
//! sides hold it for a pointer swap only.

use std::sync::Mutex;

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

    /// Replaces any value not yet taken.
    pub fn write(&self, value: T) {
        let _ = value;
        todo!()
    }

    /// Takes the latest value, leaving the slot empty until the next write.
    pub fn take(&self) -> Option<T> {
        todo!()
    }

    pub fn has_value(&self) -> bool {
        todo!()
    }
}
