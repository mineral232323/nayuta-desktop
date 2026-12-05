//! `dict/lexicon.ndict` (`NDX2`) mmap-ed reading → surface dictionary.
//!
//! Layout (little-endian, every section 4-byte aligned, 64-byte header):
//!
//! ```text
//!  0 magic "NDX2" / 4 version / 8 reading_count / 12 entry_count / 16 max_reading_len
//! 20 reading_chars_off / 24 reading_chars_len (UTF-16 code units)
//! 28 surface_chars_off / 32 surface_chars_len
//! 36 reading_offsets_off (rc+1 u32) / 40 entry_start_off (rc u32)
//! 44 entry_count_off (rc u16) / 48 surface_offsets_off (ec+1 u32)
//! 52 costs_off (ec i16 = -logP * 100)
//! ```

use std::fmt;
use std::path::{Path, PathBuf};

use memmap2::Mmap;

use crate::bytes::{align4, i16_at, u16_at, u32_at, utf16_to_string, utf16_units};
use crate::error::{EngineError, Result};
use crate::lattice::ArcCandidate;

/// `NDX2` magic.
pub const NDICT_MAGIC: u32 = 0x3258_444E;
/// Supported `.ndict` version.
pub const NDICT_VERSION: u32 = 1;
/// Size of the `.ndict` header in bytes.
pub const NDICT_HEADER: usize = 64;
/// Cost of a one-character unknown-word arc (1/100 nat).
pub const UNKNOWN_COST: i32 = 2500;

enum Buffer {
    Mapped(Mmap),
    Owned(Vec<u8>),
}

impl Buffer {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Buffer::Mapped(mmap) => mmap,
            Buffer::Owned(vec) => vec,
        }
    }
}

impl fmt::Debug for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Buffer::Mapped(_) => "mmap",
            Buffer::Owned(_) => "memory",
        };
        write!(f, "Buffer({kind}, {} bytes)", self.as_bytes().len())
    }
}

/// A `.ndict` dictionary. Either mmap-ed from disk or packed in memory for tests.
pub struct Dictionary {
    buf: Buffer,
    reading_count: usize,
    entry_total: usize,
    max_reading_length: usize,
    reading_chars_off: usize,
    reading_chars_len: usize,
    surface_chars_off: usize,
    surface_chars_len: usize,
    reading_offsets_off: usize,
    entry_start_off: usize,
    entry_count_off: usize,
    surface_offsets_off: usize,
    costs_off: usize,
    source: PathBuf,
    unknown_cost: i32,
}

impl fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dictionary")
            .field("source", &self.source)
            .field("buf", &self.buf)
            .field("readings", &self.reading_count)
            .field("entries", &self.entry_total)
            .field("max_reading_length", &self.max_reading_length)
            .finish()
    }
}

impl Dictionary {
    /// Memory-maps `path` and parses the header.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = std::fs::File::open(&path).map_err(|e| EngineError::io(&path, e))?;
        // SAFETY: the asset is read-only; we only ever read through the map.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|e| EngineError::io(&path, e))?;
        Self::from_buffer(Buffer::Mapped(mmap), path)
    }

    /// Parses an in-memory `.ndict` image.
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Result<Self> {
        Self::from_buffer(Buffer::Owned(bytes.into()), PathBuf::from("<memory>"))
    }

    fn from_buffer(buf: Buffer, source: PathBuf) -> Result<Self> {
        {
            let data = buf.as_bytes();
            if data.len() < NDICT_HEADER {
                return Err(EngineError::Truncated {
                    kind: "ndict",
                    needed: NDICT_HEADER,
                    available: data.len(),
                });
            }
            let magic = u32_at(data, 0).unwrap_or_default();
            if magic != NDICT_MAGIC {
                return Err(EngineError::BadHeader {
                    kind: "ndict",
                    detail: format!("bad magic 0x{magic:08X} (expected 0x{NDICT_MAGIC:08X})"),
                });
            }
            let version = u32_at(data, 4).unwrap_or_default();
            if version != NDICT_VERSION {
                return Err(EngineError::BadHeader {
                    kind: "ndict",
                    detail: format!("unsupported version {version}"),
                });
            }
        }

        let data = buf.as_bytes();
        let field = |off: usize| u32_at(data, off).unwrap_or_default() as usize;
        let dict = Dictionary {
            reading_count: field(8),
            entry_total: field(12),
            max_reading_length: field(16),
            reading_chars_off: field(20),
            reading_chars_len: field(24),
            surface_chars_off: field(28),
            surface_chars_len: field(32),
            reading_offsets_off: field(36),
            entry_start_off: field(40),
            entry_count_off: field(44),
            surface_offsets_off: field(48),
            costs_off: field(52),
            unknown_cost: UNKNOWN_COST,
            source,
            buf,
        };
        dict.check_sections()?;
        Ok(dict)
    }

    /// Verifies that all declared sections fit inside the buffer.
    fn check_sections(&self) -> Result<()> {
        let len = self.buf.as_bytes().len();
        let need = |off: usize, count: usize, size: usize, kind: &'static str| -> Result<()> {
            let needed = off
                .checked_add(count.saturating_mul(size))
                .ok_or_else(|| EngineError::BadHeader {
                    kind: "ndict",
                    detail: format!("{kind} section overflows"),
                })?;
            if needed > len {
                return Err(EngineError::Truncated {
                    kind: "ndict",
                    needed,
                    available: len,
                });
            }
            Ok(())
        };
        need(self.reading_chars_off, self.reading_chars_len, 2, "reading_chars")?;
        need(self.surface_chars_off, self.surface_chars_len, 2, "surface_chars")?;
        need(self.reading_offsets_off, self.reading_count + 1, 4, "reading_offsets")?;
        need(self.entry_start_off, self.reading_count, 4, "entry_start")?;
        need(self.entry_count_off, self.reading_count, 2, "entry_count")?;
        need(self.surface_offsets_off, self.entry_total + 1, 4, "surface_offsets")?;
        need(self.costs_off, self.entry_total, 2, "costs")?;
        if self.reading_count == 0 || self.entry_total == 0 {
            return Err(EngineError::BadHeader {
                kind: "ndict",
                detail: "dictionary is empty".to_string(),
            });
        }
        Ok(())
    }

    /// Raw `.ndict` image (used to persist a packed dictionary in tests).
    pub fn as_bytes(&self) -> &[u8] {
        self.buf.as_bytes()
    }

    /// Where this dictionary was loaded from.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Number of distinct readings.
    pub fn reading_count(&self) -> usize {
        self.reading_count
    }

    /// Total number of entries (reading, surface) pairs.
    pub fn entry_total(&self) -> usize {
        self.entry_total
    }

    /// Maximum reading length in characters (1/100-nat cost units are unrelated).
    pub fn max_reading_length(&self) -> usize {
        self.max_reading_length
    }

    /// Cost used for one-character unknown-word arcs.
    pub fn unknown_cost(&self) -> i32 {
        self.unknown_cost
    }

    /// Number of surfaces registered for `reading_index`.
    ///
    /// The header stores this as an **unsigned** `u16`; reading it as `i16` would make
    /// readings with 32768+ entries look empty.
    pub fn surface_count_of(&self, reading_index: usize) -> usize {
        if reading_index >= self.reading_count {
            return 0;
        }
        let data = self.buf.as_bytes();
        u16_at(data, self.entry_count_off + reading_index * 2).unwrap_or(0) as usize
    }

    /// Surface string of the `k`-th entry of `reading_index`.
    pub fn surface_of(&self, reading_index: usize, k: usize) -> Option<String> {
        if reading_index >= self.reading_count {
            return None;
        }
        let data = self.buf.as_bytes();
        let first = u32_at(data, self.entry_start_off + reading_index * 4)? as usize;
        let idx = first.checked_add(k)?;
        if idx >= self.entry_total {
            return None;
        }
        let start = u32_at(data, self.surface_offsets_off + idx * 4)? as usize;
        let end = u32_at(data, self.surface_offsets_off + (idx + 1) * 4)? as usize;
        let len = end.checked_sub(start)?;
        let units = utf16_units(data, self.surface_chars_off + start * 2, len)?;
        Some(utf16_to_string(&units))
    }

    /// Dictionary cost (1/100 nat) of the `k`-th entry of `reading_index`.
    pub fn cost_of(&self, reading_index: usize, k: usize) -> Option<i32> {
        if reading_index >= self.reading_count {
            return None;
        }
        let data = self.buf.as_bytes();
        let first = u32_at(data, self.entry_start_off + reading_index * 4)? as usize;
        let idx = first.checked_add(k)?;
        if idx >= self.entry_total {
            return None;
        }
        i16_at(data, self.costs_off + idx * 2).map(i32::from)
    }

    /// Byte offset and code-unit length of reading `reading_index` inside `reading_chars`.
    fn reading_bounds(&self, reading_index: usize) -> (usize, usize) {
        let data = self.buf.as_bytes();
        let start = u32_at(data, self.reading_offsets_off + reading_index * 4).unwrap_or(0) as usize;
        let end =
            u32_at(data, self.reading_offsets_off + (reading_index + 1) * 4).unwrap_or(0) as usize;
        (
            self.reading_chars_off + start * 2,
            end.saturating_sub(start),
        )
    }

    /// Number of UTF-16 code units needed to encode `text`.
    pub fn utf16_len(text: &[char]) -> usize {
        text.iter().map(|ch| ch.len_utf16()).sum()
    }

    /// Binary-searches `text` among the readings.
    ///
    /// [`Dictionary::index_of_reading_utf16`] is the allocation-free form; this one encodes
    /// `text` to UTF-16 code units once and delegates.
    pub fn index_of_reading(&self, text: &[char]) -> Option<usize> {
        if self.reading_count == 0 {
            return None;
        }
        // Readings are short (at most 24 characters), so a stack buffer keeps the hot path free
        // of heap allocations while still handling non-BMP characters (two units each).
        const STACK_UNITS: usize = 64;
        let mut stack = [0u16; STACK_UNITS];
        let mut heap: Vec<u16> = Vec::new();
        let units: &[u16] = if Dictionary::utf16_len(text) <= STACK_UNITS {
            let mut len = 0usize;
            for ch in text {
                let mut buf = [0u16; 2];
                let encoded = ch.encode_utf16(&mut buf);
                stack[len..len + encoded.len()].copy_from_slice(encoded);
                len += encoded.len();
            }
            &stack[..len]
        } else {
            heap.reserve(Dictionary::utf16_len(text));
            for ch in text {
                let mut buf = [0u16; 2];
                heap.extend_from_slice(ch.encode_utf16(&mut buf));
            }
            &heap
        };
        self.index_of_reading_utf16(units)
    }

    /// Binary-searches a query given as **UTF-16 code units**.
    ///
    /// `NDX2` keeps readings sorted by UTF-16 code-unit order, so the query is compared unit by
    /// unit against the mmap-ed bytes (never by UTF-8 bytes, and never by `char` scalar values,
    /// which would mis-order surrogate pairs). No allocation happens per search step.
    pub fn index_of_reading_utf16(&self, text: &[u16]) -> Option<usize> {
        if self.reading_count == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.reading_count - 1;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            match self.compare_reading(mid, text) {
                ord if ord < 0 => lo = mid + 1,
                ord if ord > 0 => {
                    if mid == 0 {
                        return None;
                    }
                    hi = mid - 1;
                }
                _ => return Some(mid),
            }
        }
        None
    }

    /// Compares reading `idx` against `text` (negative: reading < text).
    fn compare_reading(&self, idx: usize, text: &[u16]) -> i32 {
        let data = self.buf.as_bytes();
        let (base, len) = self.reading_bounds(idx);
        let n = len.min(text.len());
        for (i, expected) in text.iter().take(n).enumerate() {
            let unit = match u16_at(data, base + i * 2) {
                Some(unit) => unit,
                // A corrupt offset behaves as "reading ended": never panic on bad assets.
                None => return -1,
            };
            if unit != *expected {
                return i32::from(unit) - i32::from(*expected);
            }
        }
        (len as i32).saturating_sub(text.len() as i32)
    }

    /// Dictionary candidates for `read[from..to]`, in storage order (Unicode order, not cost order).
    pub fn candidates(
        &self,
        read: &[char],
        from: usize,
        to: usize,
        limit: usize,
    ) -> Option<Vec<ArcCandidate>> {
        let span = read.get(from..to)?;
        let idx = self.index_of_reading(span)?;
        let count = self.surface_count_of(idx).min(limit);
        if count == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for k in 0..count {
            let surface = self.surface_of(idx, k)?;
            let cost = self.cost_of(idx, k).unwrap_or(self.unknown_cost);
            out.push(ArcCandidate { surface, cost });
        }
        Some(out)
    }

    /// Builds an in-memory `.ndict` with the exact same layout as the training exporter.
    ///
    /// `readings` must already be sorted in UTF-16 code unit order for
    /// [`Dictionary::index_of_reading`] to find them. `counts` is written as an unsigned
    /// `u16`, exactly like the exporter, so a count of 40000 round-trips as 40000.
    pub fn pack_for_test(
        readings: &[&str],
        surfaces: &[&str],
        costs: &[i32],
        starts: &[usize],
        counts: &[usize],
    ) -> Result<Self> {
        let rc = readings.len();
        let ec = surfaces.len();
        if starts.len() != rc || counts.len() != rc {
            return Err(EngineError::other(
                "pack_for_test: starts/counts must match readings",
            ));
        }
        if costs.len() != ec {
            return Err(EngineError::other(
                "pack_for_test: costs must match surfaces",
            ));
        }

        let reading_units: Vec<u16> = readings
            .iter()
            .flat_map(|s| s.encode_utf16())
            .collect();
        let surface_units: Vec<u16> = surfaces
            .iter()
            .flat_map(|s| s.encode_utf16())
            .collect();
        let r_len = reading_units.len();
        let s_len = surface_units.len();

        let reading_chars_off = NDICT_HEADER;
        let surface_chars_off = align4(reading_chars_off + r_len * 2);
        let reading_offsets_off = align4(surface_chars_off + s_len * 2);
        let surface_offsets_off = reading_offsets_off + 4 * (rc + 1);
        let entry_start_off = surface_offsets_off + 4 * (ec + 1);
        let entry_count_off = entry_start_off + 4 * rc;
        let costs_off = entry_count_off + 2 * rc;
        let total = costs_off + 2 * ec;

        let mut buf = vec![0u8; total];
        fn put_u32(buf: &mut [u8], off: usize, value: u32) {
            buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn put_u16(buf: &mut [u8], off: usize, value: u16) {
            buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
        }
        put_u32(&mut buf, 0, NDICT_MAGIC);
        put_u32(&mut buf, 4, NDICT_VERSION);
        put_u32(&mut buf, 8, rc as u32);
        put_u32(&mut buf, 12, ec as u32);
        put_u32(
            &mut buf,
            16,
            readings
                .iter()
                .map(|s| s.encode_utf16().count())
                .max()
                .unwrap_or(1) as u32,
        );
        put_u32(&mut buf, 20, reading_chars_off as u32);
        put_u32(&mut buf, 24, r_len as u32);
        put_u32(&mut buf, 28, surface_chars_off as u32);
        put_u32(&mut buf, 32, s_len as u32);
        put_u32(&mut buf, 36, reading_offsets_off as u32);
        put_u32(&mut buf, 40, entry_start_off as u32);
        put_u32(&mut buf, 44, entry_count_off as u32);
        put_u32(&mut buf, 48, surface_offsets_off as u32);
        put_u32(&mut buf, 52, costs_off as u32);

        let mut off = reading_chars_off;
        for unit in &reading_units {
            buf[off..off + 2].copy_from_slice(&unit.to_le_bytes());
            off += 2;
        }
        let mut off = surface_chars_off;
        for unit in &surface_units {
            buf[off..off + 2].copy_from_slice(&unit.to_le_bytes());
            off += 2;
        }

        let mut acc = 0u32;
        for (i, reading) in readings.iter().enumerate() {
            put_u32(&mut buf, reading_offsets_off + i * 4, acc);
            acc += reading.encode_utf16().count() as u32;
        }
        put_u32(&mut buf, reading_offsets_off + rc * 4, acc);
        let mut acc = 0u32;
        for (i, surface) in surfaces.iter().enumerate() {
            put_u32(&mut buf, surface_offsets_off + i * 4, acc);
            acc += surface.encode_utf16().count() as u32;
        }
        put_u32(&mut buf, surface_offsets_off + ec * 4, acc);

        for i in 0..rc {
            put_u32(&mut buf, entry_start_off + i * 4, starts[i] as u32);
            let count = u16::try_from(counts[i]).map_err(|_| {
                EngineError::other(format!("pack_for_test: count {} exceeds u16", counts[i]))
            })?;
            put_u16(&mut buf, entry_count_off + i * 2, count);
        }
        for (i, cost) in costs.iter().enumerate() {
            let cost = i16::try_from(*cost).map_err(|_| {
                EngineError::other(format!("pack_for_test: cost {cost} out of i16 range"))
            })?;
            put_u16(&mut buf, costs_off + i * 2, cost as u16);
        }

        Self::from_buffer(Buffer::Owned(buf), PathBuf::from("<packed>"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::CandidateSource;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    fn sample() -> Dictionary {
        // Readings must be in UTF-16 order: あ < い < きょう < ん.
        Dictionary::pack_for_test(
            &["あ", "い", "きょう", "ん"],
            &["亜", "胃", "今日", "京", "ん"],
            &[3000, 3500, 1200, 900, 2500],
            &[0, 1, 2, 4],
            &[1, 1, 2, 1],
        )
        .unwrap()
    }

    #[test]
    fn header_round_trip() {
        let d = sample();
        assert_eq!(d.reading_count(), 4);
        assert_eq!(d.entry_total(), 5);
        assert_eq!(d.max_reading_length(), 3);
        assert_eq!(d.unknown_cost(), 2500);
    }

    #[test]
    fn lookup_matches_on_utf16_order() {
        let d = sample();
        assert_eq!(d.index_of_reading(&chars("あ")), Some(0));
        assert_eq!(d.index_of_reading(&chars("きょう")), Some(2));
        assert_eq!(d.index_of_reading(&chars("ん")), Some(3));
        assert_eq!(d.index_of_reading(&chars("きよう")), None);
        assert_eq!(d.index_of_reading(&chars("う")), None);
        assert_eq!(d.index_of_reading(&chars("")), None);
    }

    /// Readings that contain surrogate pairs must be ordered and found by UTF-16 code units.
    fn non_bmp() -> Dictionary {
        // UTF-16 code-unit order: ん (0x3093) < U+10000 (D800 DC00) < U+20B9F (D842 DF9F)
        // < U+E000 (E000). Scalar-value order would place U+E000 before U+10000, so this
        // dictionary only resolves correctly with a unit-wise comparison.
        Dictionary::pack_for_test(
            &["ん", "\u{10000}", "𠮟", "\u{E000}"],
            &["ん", "一", "𠮟", "私用"],
            &[2500, 1000, 1100, 1200],
            &[0, 1, 2, 3],
            &[1, 1, 1, 1],
        )
        .unwrap()
    }

    #[test]
    fn index_of_reading_handles_non_bmp_characters() {
        let d = non_bmp();
        assert_eq!(d.reading_count(), 4);

        // A supplementary character (surrogate pair) is found exactly.
        assert_eq!(d.index_of_reading(&chars("𠮟")), Some(2));
        assert_eq!(d.index_of_reading(&chars("\u{10000}")), Some(1));

        // Code-unit order, not scalar order: U+10000 (D800 DC00) < U+E000.
        assert_eq!(d.index_of_reading(&chars("\u{E000}")), Some(3));

        // Unknown supplementary characters still terminate the search (never loop or panic).
        assert_eq!(d.index_of_reading(&chars("🙂")), None);
        assert_eq!(d.index_of_reading(&chars("あ")), None);

        // Surfaces round-trip through UTF-16 as well.
        let idx = d.index_of_reading(&chars("𠮟")).unwrap();
        assert_eq!(d.surface_of(idx, 0).as_deref(), Some("𠮟"));
        assert_eq!(d.cost_of(idx, 0), Some(1100));
    }

    #[test]
    fn index_of_reading_utf16_matches_char_api() {
        let d = non_bmp();
        let units: Vec<u16> = "𠮟".encode_utf16().collect();
        assert_eq!(d.index_of_reading_utf16(&units), Some(2));
        assert_eq!(d.index_of_reading_utf16(&[]), None);
        assert_eq!(d.index_of_reading_utf16(&"ぬ".encode_utf16().collect::<Vec<_>>()), None);
        // Both entry points agree for every reading and for a missing one.
        for reading in ["ん", "\u{10000}", "𠮟", "\u{E000}", "あ"] {
            let by_chars = d.index_of_reading(&chars(reading));
            let by_units = d.index_of_reading_utf16(&reading.encode_utf16().collect::<Vec<_>>());
            assert_eq!(by_chars, by_units, "reading {reading}");
        }
    }

    #[test]
    fn candidates_work_for_non_bmp_readings() {
        let d = non_bmp();
        let read = chars("𠮟");
        let cands = d.candidates(&read, 0, 1, 8).unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].surface, "𠮟");
        assert_eq!(cands[0].cost, 1100);
    }

    #[test]
    fn surfaces_and_costs() {
        let d = sample();
        let idx = d.index_of_reading(&chars("きょう")).unwrap();
        assert_eq!(d.surface_count_of(idx), 2);
        assert_eq!(d.surface_of(idx, 0).as_deref(), Some("今日"));
        assert_eq!(d.surface_of(idx, 1).as_deref(), Some("京"));
        assert_eq!(d.cost_of(idx, 0), Some(1200));
        assert_eq!(d.cost_of(idx, 1), Some(900));
        assert_eq!(d.surface_of(3, 1), None);
    }

    #[test]
    fn candidates_are_limited_but_not_sorted() {
        let d = sample();
        let cands = d.candidates(&chars("きょう"), 0, 3, 8).unwrap();
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].surface, "今日");
        // Storage order (Unicode), not cost order: 今日 (1200) before 京 (900).
        assert_eq!(cands[1].surface, "京");
        assert!(d.candidates(&chars("きょう"), 0, 3, 1).unwrap().len() == 1);
        assert!(d.candidates(&chars("ぬ"), 0, 1, 8).is_none());
    }

    #[test]
    fn candidate_source_matches_dictionary() {
        let d = sample();
        let read = chars("きょう");
        let src = crate::lattice::DictionarySource::new(&d, 8);
        let cands = src.candidates(&read, 0, 3).unwrap();
        assert_eq!(cands.len(), 2);
        assert!(src.candidates(&read, 0, 2).is_none());
    }

    #[test]
    fn entry_count_is_unsigned_u16() {
        // 40000 surfaces is above i16::MAX; a signed read would report a negative count.
        let surfaces: Vec<String> = (0..40_000).map(|i| format!("表{i}")).collect();
        let refs: Vec<&str> = surfaces.iter().map(String::as_str).collect();
        let costs = vec![100i32; refs.len()];
        let d = Dictionary::pack_for_test(&["あ"], &refs, &costs, &[0], &[refs.len()]).unwrap();
        let idx = d.index_of_reading(&chars("あ")).unwrap();
        assert_eq!(d.surface_count_of(idx), 40_000);
        assert_eq!(d.surface_of(idx, 39_999).as_deref(), Some("表39999"));
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = vec![0u8; NDICT_HEADER];
        bytes[0] = b'X';
        assert!(Dictionary::from_bytes(bytes).is_err());
    }

    #[test]
    fn rejects_truncated_buffer() {
        assert!(Dictionary::from_bytes(vec![0u8; 8]).is_err());
    }
}
