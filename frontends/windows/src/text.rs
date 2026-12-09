//! UTF-16 ↔ UTF-8 helpers and span layout for Windows TSF `ITfRange` / display attributes.

use nayuta_proto::{PreeditSpan, PreeditStyle};

/// Maximum number of Unicode scalar values sent as surrounding context to the daemon.
pub const MAX_SURROUNDING_CHARS: usize = 64;

/// Number of Unicode scalar values read after the caret as the refiner's right context.
pub const MAX_RIGHT_CONTEXT_CHARS: usize = 32;

/// A single preedit span expressed in UTF-16 code-unit offsets (what TSF `ITfRange::ShiftStart`
/// and `ITfRange::ShiftEnd` operate on).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf16Span {
    pub start: i32,
    pub end: i32,
    pub style: PreeditStyle,
}

/// Flattened preedit ready to write into a TSF `ITfComposition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlattenedPreedit {
    pub utf16: Vec<u16>,
    pub spans: Vec<Utf16Span>,
    /// Caret position in UTF-16 code units (end of the focused `Selected` span, or end of text).
    pub cursor_utf16: i32,
}

/// Encodes `text` as a NUL-terminated UTF-16 buffer for Win32 `*W` APIs.
pub fn to_utf16_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encodes `text` as raw UTF-16 code units (no trailing NUL), for `ITfRange::SetText`.
pub fn to_utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Decodes a UTF-16 slice (ignoring invalid unpaired surrogates cleanly) and keeps at most the
/// last [`MAX_SURROUNDING_CHARS`] Unicode scalar values.
pub fn surrounding_from_utf16(units: &[u16]) -> String {
    let decoded = String::from_utf16_lossy(units);
    let total = decoded.chars().count();
    if total <= MAX_SURROUNDING_CHARS {
        return decoded;
    }
    decoded
        .chars()
        .skip(total - MAX_SURROUNDING_CHARS)
        .collect()
}

/// Decodes up to [`MAX_RIGHT_CONTEXT_CHARS`] leading Unicode scalar values of the text after the
/// caret, stopping at the first line break (a following line is not the same sentence).
pub fn right_context_from_utf16(units: &[u16]) -> String {
    let decoded = String::from_utf16_lossy(units);
    decoded
        .split(['\n', '\r'])
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_RIGHT_CONTEXT_CHARS)
        .collect()
}

/// Flattens daemon [`PreeditSpan`]s into a single UTF-16 buffer with per-span UTF-16 offsets and
/// caret location.
pub fn flatten_preedit(spans: &[PreeditSpan]) -> FlattenedPreedit {
    flatten_preedit_with_cursor(spans, None)
}

/// Flattens daemon [`PreeditSpan`]s into UTF-16, honoring an explicit character caret offset.
pub fn flatten_preedit_with_cursor(
    spans: &[PreeditSpan],
    preedit_cursor: Option<usize>,
) -> FlattenedPreedit {
    let mut utf16 = Vec::new();
    let mut out_spans = Vec::with_capacity(spans.len());
    let mut cursor_utf16 = None;

    for span in spans {
        let start = utf16.len() as i32;
        utf16.extend(span.text.encode_utf16());
        let end = utf16.len() as i32;
        if end > start {
            out_spans.push(Utf16Span {
                start,
                end,
                style: span.style,
            });
            if span.style == PreeditStyle::Selected {
                cursor_utf16 = Some(end);
            }
        }
    }

    let total = utf16.len() as i32;
    let resolved_cursor = match preedit_cursor {
        Some(char_pos) => {
            let mut units = 0i32;
            let mut remaining = char_pos;
            for span in spans {
                for ch in span.text.chars() {
                    if remaining == 0 {
                        break;
                    }
                    units += ch.len_utf16() as i32;
                    remaining -= 1;
                }
                if remaining == 0 {
                    break;
                }
            }
            units
        }
        None => cursor_utf16.unwrap_or(total),
    };
    FlattenedPreedit {
        utf16,
        spans: out_spans,
        cursor_utf16: resolved_cursor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_preedit_computes_utf16_offsets_including_surrogate_pairs() {
        let spans = vec![
            PreeditSpan {
                text: "今日は".to_string(),
                style: PreeditStyle::Selected,
            },
            PreeditSpan {
                text: "😀天気".to_string(),
                style: PreeditStyle::Underline,
            },
        ];
        let flat = flatten_preedit(&spans);
        // "今日は" = 3 UTF-16 units; "😀" = 2 UTF-16 units; "天気" = 2 UTF-16 units.
        assert_eq!(flat.utf16.len(), 7);
        assert_eq!(
            flat.spans,
            vec![
                Utf16Span {
                    start: 0,
                    end: 3,
                    style: PreeditStyle::Selected
                },
                Utf16Span {
                    start: 3,
                    end: 7,
                    style: PreeditStyle::Underline
                },
            ]
        );
        assert_eq!(flat.cursor_utf16, 3);
    }

    #[test]
    fn flatten_preedit_with_cursor_uses_utf16_offset_for_explicit_cursor() {
        let spans = vec![PreeditSpan {
            text: "😀きょは".to_string(),
            style: PreeditStyle::Underline,
        }];
        // Cursor at char index 2 (after "😀き"): 2 + 1 = 3 UTF-16 units.
        let flat = flatten_preedit_with_cursor(&spans, Some(2));
        assert_eq!(flat.cursor_utf16, 3);
    }

    #[test]
    fn surrounding_from_utf16_caps_at_64_chars() {
        let long: String = (0..100).map(|_| 'あ').collect();
        let units = to_utf16(&long);
        let ctx = surrounding_from_utf16(&units);
        assert_eq!(ctx.chars().count(), MAX_SURROUNDING_CHARS);

        // Surrogate pairs count as 1 char each.
        let emoji = "😀".repeat(70);
        let ctx_emoji = surrounding_from_utf16(&to_utf16(&emoji));
        assert_eq!(ctx_emoji.chars().count(), MAX_SURROUNDING_CHARS);
    }
}
