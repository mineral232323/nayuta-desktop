//! Little-endian primitive readers shared by the binary asset loaders.

/// Reads a `u32` at `off`.
pub(crate) fn u32_at(buf: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let bytes = buf.get(off..end)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Reads a `u16` at `off`.
pub(crate) fn u16_at(buf: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let bytes = buf.get(off..end)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Reads an `i16` at `off`.
pub(crate) fn i16_at(buf: &[u8], off: usize) -> Option<i16> {
    let end = off.checked_add(2)?;
    let bytes = buf.get(off..end)?;
    Some(i16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Reads `len` UTF-16LE code units starting at `off`.
pub(crate) fn utf16_units(buf: &[u8], off: usize, len: usize) -> Option<Vec<u16>> {
    let bytes = buf.get(off..off.checked_add(len.checked_mul(2)?)?)?;
    let (pairs, _) = bytes.as_chunks::<2>();
    Some(pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect())
}

/// Decodes UTF-16 code units (unpaired surrogates become `U+FFFD`).
pub(crate) fn utf16_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// Rounds `n` up to the next multiple of four.
pub(crate) fn align4(n: usize) -> usize {
    (n + 3) & !3
}
