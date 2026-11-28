//! Compact storage for many short byte strings (paths).
//!
//! Ports `src/packed_strings.{h,cpp}`. One contiguous byte buffer plus an
//! offset per string. Strings are raw path bytes as produced by
//! [`crate::platform::path_bytes`]: not necessarily UTF-8 on Unix, WTF-8 on
//! Windows.
//!
//! Deviation: no trailing NUL per string (the C++ keeps one for C APIs;
//! nothing in Rust needs it).

/// Many byte strings in one allocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackedStrings {
    data: Vec<u8>,
    /// Start of string `i` in `data`; string `i` ends where `i + 1` starts,
    /// or at `data.len()` for the last one.
    offsets: Vec<u32>,
}

impl PackedStrings {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserves room for `count` strings of about `avg_len` bytes each.
    pub fn with_capacity(count: usize, avg_len: usize) -> Self {
        let _ = (count, avg_len);
        todo!()
    }

    pub fn push(&mut self, s: &[u8]) {
        let _ = s;
        todo!()
    }

    /// Panics if `idx >= self.len()`.
    pub fn get(&self, idx: usize) -> &[u8] {
        let _ = idx;
        todo!()
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u8]> + DoubleEndedIterator + '_ {
        (0..self.len()).map(|i| self.get(i))
    }

    /// Appends all strings of `other`, keeping their order.
    pub fn append(&mut self, other: PackedStrings) {
        let _ = other;
        todo!()
    }

    pub fn shrink_to_fit(&mut self) {
        self.data.shrink_to_fit();
        self.offsets.shrink_to_fit();
    }

    pub fn clear(&mut self) {
        self.data.clear();
        self.offsets.clear();
    }
}
