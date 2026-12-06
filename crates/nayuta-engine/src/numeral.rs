//! Composite Japanese numeral reading → Arabic numeral transducer (`Numeral.kt`).
//!
//! Converts multi-digit / composite numeral readings (e.g., `"せんきゅうひゃくきゅうじゅういち"`
//! → `"1991"`, `"さんびゃく"` → `"300"`, `"よんじゅうご"` → `"45"`) into Arabic numerals,
//! while ignoring ambiguous single-word readings (`"に"`, `"せん"`, `"ご"`, `"じゅう"`, etc.).

/// Default cost given to synthesized numeral lattice arcs (1/100 nat = 12.00 nat).
pub const DEFAULT_NUMERAL_COST: i32 = 1200;

const SINGLE_DIGITS: &[(&str, i64)] = &[
    ("きゅう", 9),
    ("しち", 7),
    ("なな", 7),
    ("はち", 8),
    ("よん", 4),
    ("ろく", 6),
    ("いち", 1),
    ("さん", 3),
    ("ご", 5),
    ("く", 9),
    ("し", 4),
    ("に", 2),
];

const HUNDREDS: &[(&str, i64)] = &[
    ("きゅうひゃく", 900),
    ("はっぴゃく", 800),
    ("ななひゃく", 700),
    ("ろっぴゃく", 600),
    ("さんびゃく", 300),
    ("よんひゃく", 400),
    ("にひゃく", 200),
    ("ごひゃく", 500),
    ("ひゃく", 100),
];

const THOUSANDS: &[(&str, i64)] = &[
    ("きゅうせん", 9000),
    ("はっせん", 8000),
    ("ななせん", 7000),
    ("ろくせん", 6000),
    ("よんせん", 4000),
    ("さんぜん", 3000),
    ("いっせん", 1000),
    ("にせん", 2000),
    ("ごせん", 5000),
    ("せん", 1000),
];

const TEN_MULTS: &[(&str, i64)] = &[
    ("きゅう", 9),
    ("はち", 8),
    ("なな", 7),
    ("ろく", 6),
    ("よん", 4),
    ("さん", 3),
    ("ご", 5),
    ("に", 2),
];

struct Under10000 {
    value: i64,
    next_pos: usize,
    parts: usize,
    ambig_single: bool,
}

fn parse_under_10000(s: &str, pos: usize) -> Option<Under10000> {
    if pos >= s.len() {
        return None;
    }
    let mut value = 0i64;
    let mut parts = 0usize;
    let mut ambig_single = false;
    let mut cur = pos;

    for &(rd, v) in THOUSANDS {
        if s[cur..].starts_with(rd) {
            value += v;
            cur += rd.len();
            parts += 1;
            if rd == "せん" {
                ambig_single = true;
            }
            break;
        }
    }

    for &(rd, v) in HUNDREDS {
        if s[cur..].starts_with(rd) {
            value += v;
            cur += rd.len();
            parts += 1;
            ambig_single = false;
            break;
        }
    }

    let mut matched_ten = false;
    for &(rd, mult) in TEN_MULTS {
        if let Some(after_mult) = s[cur..].strip_prefix(rd) {
            if after_mult.starts_with("じゅう") {
                value += mult * 10;
                cur += rd.len() + "じゅう".len();
                parts += 1;
                matched_ten = true;
                ambig_single = false;
                break;
            }
        }
    }
    if !matched_ten && s[cur..].starts_with("じゅう") {
        value += 10;
        cur += "じゅう".len();
        parts += 1;
        if parts == 1 {
            ambig_single = true;
        }
    }

    for &(rd, d) in SINGLE_DIGITS {
        if s[cur..].starts_with(rd) {
            value += d;
            cur += rd.len();
            parts += 1;
            ambig_single = parts == 1;
            break;
        }
    }

    if parts == 0 {
        return None;
    }
    if parts > 1 {
        ambig_single = false;
    }
    Some(Under10000 {
        value,
        next_pos: cur,
        parts,
        ambig_single,
    })
}

/// Converts a composite Japanese numeral reading into an Arabic numeral string.
///
/// Returns `None` for non-numerals or ambiguous single-word readings (`"に"`, `"ご"`,
/// `"じゅう"`, `"せん"`, etc.).
pub fn parse_compound(reading: &str) -> Option<String> {
    if reading.is_empty() {
        return None;
    }
    let n = reading.len();
    let mut pos = 0usize;
    let mut total = 0i64;
    let mut total_parts = 0usize;
    let mut is_ambig_single = false;

    if reading.contains("おく") {
        if let Some(p) = parse_under_10000(reading, pos) {
            if reading[p.next_pos..].starts_with("おく") {
                total += p.value * 100_000_000;
                pos = p.next_pos + "おく".len();
                total_parts += p.parts + 1;
            }
        }
    }

    if reading[pos..].contains("まん") {
        if let Some(p) = parse_under_10000(reading, pos) {
            if reading[p.next_pos..].starts_with("まん") {
                total += p.value * 10_000;
                pos = p.next_pos + "まん".len();
                total_parts += p.parts + 1;
            }
        }
    }

    if pos < n {
        let p = parse_under_10000(reading, pos)?;
        if p.next_pos != n {
            return None;
        }
        total += p.value;
        pos = p.next_pos;
        total_parts += p.parts;
        is_ambig_single = if total_parts == p.parts {
            p.ambig_single
        } else {
            false
        };
    } else if total_parts == 0 {
        return None;
    }

    if pos != n || total <= 0 {
        return None;
    }
    let is_compound = total_parts >= 2 || !is_ambig_single;
    is_compound.then(|| total.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compound_numerals_and_ignores_ambiguous_singles() {
        assert_eq!(
            parse_compound("せんきゅうひゃくきゅうじゅういち").as_deref(),
            Some("1991")
        );
        assert_eq!(parse_compound("にせんご").as_deref(), Some("2005"));
        assert_eq!(parse_compound("さんびゃく").as_deref(), Some("300"));
        assert_eq!(parse_compound("よんじゅうご").as_deref(), Some("45"));
        assert_eq!(parse_compound("ひゃく").as_deref(), Some("100"));
        assert_eq!(parse_compound("いちまんごせん").as_deref(), Some("15000"));
        assert_eq!(parse_compound("いちおく").as_deref(), Some("100000000"));

        assert_eq!(parse_compound("に"), None);
        assert_eq!(parse_compound("せん"), None);
        assert_eq!(parse_compound("ご"), None);
        assert_eq!(parse_compound("じゅう"), None);
        assert_eq!(parse_compound(""), None);
        assert_eq!(parse_compound("きょう"), None);
    }
}
