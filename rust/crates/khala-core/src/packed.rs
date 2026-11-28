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

    /// Offset at which the next pushed string starts. Panics if the data
    /// would exceed 4 GiB (the offsets are `u32`).
    fn next_offset(&self) -> u32 {
        u32::try_from(self.data.len()).expect("PackedStrings data exceeds 4 GiB")
    }

    /// Reserves room for `count` strings of about `avg_len` bytes each.
    pub fn with_capacity(count: usize, avg_len: usize) -> Self {
        Self {
            data: Vec::with_capacity(count.saturating_mul(avg_len)),
            offsets: Vec::with_capacity(count),
        }
    }

    pub fn push(&mut self, s: &[u8]) {
        self.offsets.push(self.next_offset());
        self.data.extend_from_slice(s);
    }

    /// Panics if `idx >= self.len()`.
    pub fn get(&self, idx: usize) -> &[u8] {
        let start = self.offsets[idx] as usize;
        let end = self
            .offsets
            .get(idx + 1)
            .map_or(self.data.len(), |&o| o as usize);
        &self.data[start..end]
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
        let base = self.next_offset();
        self.data.extend_from_slice(&other.data);
        self.offsets.reserve(other.offsets.len());
        self.offsets.extend(other.offsets.iter().map(|&o| o + base));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_get_iter() {
        let mut p = PackedStrings::new();
        assert!(p.is_empty());
        p.push(b"abc");
        p.push(b"d");
        p.push(b"efgh");
        assert_eq!(p.len(), 3);
        assert_eq!(p.get(0), b"abc");
        assert_eq!(p.get(1), b"d");
        assert_eq!(p.get(2), b"efgh");
        let v: Vec<&[u8]> = p.iter().collect();
        assert_eq!(v, [&b"abc"[..], b"d", b"efgh"]);
        assert_eq!(p.iter().len(), 3);
        assert_eq!(p.iter().next_back(), Some(&b"efgh"[..]));
    }

    #[test]
    fn empty_strings() {
        let mut p = PackedStrings::with_capacity(4, 8);
        p.push(b"");
        p.push(b"x");
        p.push(b"");
        p.push(b"");
        assert_eq!(p.len(), 4);
        assert_eq!(p.get(0), b"");
        assert_eq!(p.get(1), b"x");
        assert_eq!(p.get(2), b"");
        assert_eq!(p.get(3), b"");
    }

    #[test]
    fn non_utf8_bytes() {
        let mut p = PackedStrings::new();
        p.push(&[0xff, 0xfe, 0x00, b'a']);
        p.push(&[0x80]);
        assert_eq!(p.get(0), &[0xff, 0xfe, 0x00, b'a']);
        assert_eq!(p.get(1), &[0x80]);
    }

    #[test]
    fn append_keeps_order_and_offsets() {
        let mut a = PackedStrings::new();
        a.push(b"one");
        a.push(b"");
        let mut b = PackedStrings::new();
        b.push(b"two");
        b.push(b"three");
        a.append(b);
        let v: Vec<&[u8]> = a.iter().collect();
        assert_eq!(v, [&b"one"[..], b"", b"two", b"three"]);
        a.append(PackedStrings::new());
        assert_eq!(a.len(), 4);
    }

    #[test]
    fn clear_and_shrink() {
        let mut p = PackedStrings::new();
        p.push(b"a");
        p.clear();
        assert!(p.is_empty());
        p.push(b"b");
        p.shrink_to_fit();
        assert_eq!(p.get(0), b"b");
    }

    #[test]
    #[should_panic]
    fn get_out_of_range_panics() {
        PackedStrings::new().get(0);
    }
}
