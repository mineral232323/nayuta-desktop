//! `dict/bigram.bin` (`NBGY`) bigram connection costs.
//!
//! CSR layout (little-endian):
//! ```text
//! magic u32 ("NBGY") / version u32 / v u32 / p u32
//! starts [u32; v + 1] / rights [u32; p] / costs [i16; p]
//! then the UTF-8 vocabulary, one word per '\n' (line i = word id i)
//! ```

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::bytes::{i16_at, u32_at};
use crate::error::{EngineError, Result};
use crate::lattice::BigramCost;

/// `NBGY` magic.
pub const BIGRAM_MAGIC: u32 = 0x5947_424E;

/// Bigram connection cost table.
pub struct BigramLM {
    bytes: Vec<u8>,
    word_ids: HashMap<String, u32>,
    words: usize,
    pairs: usize,
    starts_off: usize,
    rights_off: usize,
    costs_off: usize,
    source: PathBuf,
}

impl fmt::Debug for BigramLM {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BigramLM")
            .field("source", &self.source)
            .field("words", &self.words)
            .field("pairs", &self.pairs)
            .finish()
    }
}

impl BigramLM {
    /// Loads and parses a `bigram.bin`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let bytes = std::fs::read(&path).map_err(|e| EngineError::io(&path, e))?;
        Self::from_bytes(bytes, path)
    }

    /// Parses an in-memory `bigram.bin`.
    pub fn from_bytes(bytes: Vec<u8>, source: PathBuf) -> Result<Self> {
        let magic = u32_at(&bytes, 0).ok_or(EngineError::Truncated {
            kind: "bigram",
            needed: 16,
            available: bytes.len(),
        })?;
        if magic != BIGRAM_MAGIC {
            return Err(EngineError::BadHeader {
                kind: "bigram",
                detail: format!("bad magic 0x{magic:08X} (expected 0x{BIGRAM_MAGIC:08X})"),
            });
        }
        let words = u32_at(&bytes, 8).unwrap_or_default() as usize;
        let pairs = u32_at(&bytes, 12).unwrap_or_default() as usize;

        let starts_off = 16;
        let rights_off = starts_off + 4 * (words + 1);
        let costs_off = rights_off + 4 * pairs;
        let text_off = costs_off + 2 * pairs;
        if text_off > bytes.len() {
            return Err(EngineError::Truncated {
                kind: "bigram",
                needed: text_off,
                available: bytes.len(),
            });
        }

        let text = String::from_utf8_lossy(&bytes[text_off..]).into_owned();
        let mut word_ids: HashMap<String, u32> = HashMap::with_capacity(words * 2);
        for (i, line) in text.split('\n').take(words).enumerate() {
            if !line.is_empty() {
                word_ids.insert(line.to_string(), i as u32);
            }
        }

        Ok(BigramLM {
            bytes,
            word_ids,
            words,
            pairs,
            starts_off,
            rights_off,
            costs_off,
            source,
        })
    }

    /// Raw `bigram.bin` image.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Where this table was loaded from.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Number of vocabulary words.
    pub fn words(&self) -> usize {
        self.words
    }

    /// Number of observed pairs.
    pub fn pairs(&self) -> usize {
        self.pairs
    }

    fn start_of(&self, word: usize) -> u32 {
        u32_at(&self.bytes, self.starts_off + word * 4).unwrap_or(0)
    }

    fn right_at(&self, index: usize) -> u32 {
        u32_at(&self.bytes, self.rights_off + index * 4).unwrap_or(u32::MAX)
    }

    fn cost_at(&self, index: usize) -> i32 {
        i16_at(&self.bytes, self.costs_off + index * 2).unwrap_or(0) as i32
    }

    /// Connection cost (1/100 nat) of `prev → cur`, or `None` when unobserved.
    ///
    /// When a compound numeral+counter surface such as `"一週間"` or `"一ヶ月"` is not itself in
    /// the bigram vocabulary, backs off to its counter suffix (`"週間"`, `"ヶ月"`) so compounds
    /// keep the same connection strength to following words (`"以上"`, `"前"`, `"後"`).
    pub fn cost(&self, prev: Option<&str>, cur: &str) -> Option<i32> {
        let prev = prev?;
        let c = *self.word_ids.get(cur)?;
        let p = match self.word_ids.get(prev) {
            Some(id) => *id as usize,
            None => {
                let suffix = numeral_counter_suffix(prev)?;
                *self.word_ids.get(suffix)? as usize
            }
        };
        if p + 1 > self.words {
            return None;
        }
        let mut lo = i64::from(self.start_of(p));
        let mut hi = i64::from(self.start_of(p + 1)) - 1;
        if lo > hi {
            return None;
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let r = self.right_at(mid as usize);
            match r.cmp(&c) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid - 1,
                std::cmp::Ordering::Equal => return Some(self.cost_at(mid as usize)),
            }
        }
        None
    }

    /// Builds an in-memory `bigram.bin` (unit tests / tooling).
    pub fn pack_for_test(
        words: &[&str],
        starts: &[u32],
        rights: &[u32],
        costs: &[i16],
    ) -> Result<Self> {
        if starts.len() != words.len() + 1 {
            return Err(EngineError::other(
                "pack_for_test: starts must be words + 1 long",
            ));
        }
        if rights.len() != costs.len() {
            return Err(EngineError::other(
                "pack_for_test: rights and costs must have the same length",
            ));
        }
        let mut bytes = Vec::with_capacity(16 + 4 * starts.len() + 4 * rights.len() + 2 * costs.len());
        bytes.extend_from_slice(&BIGRAM_MAGIC.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(words.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(rights.len() as u32).to_le_bytes());
        for s in starts {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        for r in rights {
            bytes.extend_from_slice(&r.to_le_bytes());
        }
        for c in costs {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
        bytes.extend_from_slice(words.join("\n").as_bytes());
        Self::from_bytes(bytes, PathBuf::from("<packed>"))
    }
}

impl BigramCost for BigramLM {
    fn cost(&self, prev: Option<&str>, cur: &str) -> Option<i32> {
        BigramLM::cost(self, prev, cur)
    }
}

fn is_numeral_char(c: char) -> bool {
    c.is_ascii_digit()
        || matches!(
            c,
            '０'..='９'
                | '〇'
                | '一'
                | '二'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
        )
}

/// Extracts the counter suffix after a leading numeral prefix (`"一週間"` → `Some("週間")`,
/// `"10分"` → `Some("分")`), returning `None` if there is no leading numeral or no trailing counter.
fn numeral_counter_suffix(word: &str) -> Option<&str> {
    let mut split = 0usize;
    for (idx, ch) in word.char_indices() {
        if is_numeral_char(ch) {
            split = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if split == 0 || split >= word.len() {
        return None;
    }
    Some(&word[split..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> BigramLM {
        // 0 = 今日, 1 = は, 2 = 京
        // 今日 → は = 10, 今日 → 京 = 5000, 京 → は = 900
        BigramLM::pack_for_test(
            &["今日", "は", "京"],
            &[0, 2, 2, 3],
            &[1, 2, 1],
            &[10, 5000, 900],
        )
        .unwrap()
    }

    #[test]
    fn parses_csr_header() {
        let lm = sample();
        assert_eq!(lm.words(), 3);
        assert_eq!(lm.pairs(), 3);
    }

    #[test]
    fn lookup_matches_binary_search() {
        let lm = sample();
        assert_eq!(lm.cost(Some("今日"), "は"), Some(10));
        assert_eq!(lm.cost(Some("今日"), "京"), Some(5000));
        assert_eq!(lm.cost(Some("京"), "は"), Some(900));
        assert_eq!(lm.cost(Some("は"), "今日"), None);
        assert_eq!(lm.cost(None, "は"), None);
        assert_eq!(lm.cost(Some("unknown"), "は"), None);
        assert_eq!(lm.cost(Some("今日"), "unknown"), None);
    }

    #[test]
    fn empty_row_returns_none() {
        let lm = sample();
        // 京 (id 2) has an empty row: starts[2] == starts[3].
        assert_eq!(lm.cost(Some("京"), "京"), None);
    }

    #[test]
    fn numeral_compound_backs_off_to_counter_suffix() {
        // 0 = 週間, 1 = 以上
        let lm = BigramLM::pack_for_test(&["週間", "以上"], &[0, 1, 1], &[1], &[416]).unwrap();
        assert_eq!(lm.cost(Some("週間"), "以上"), Some(416));
        assert_eq!(lm.cost(Some("一週間"), "以上"), Some(416));
        assert_eq!(lm.cost(Some("1週間"), "以上"), Some(416));
        assert_eq!(lm.cost(Some("未登録語"), "以上"), None);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = vec![0u8; 32];
        bytes[0] = b'X';
        assert!(BigramLM::from_bytes(bytes, PathBuf::from("<test>")).is_err());
    }

    #[test]
    fn rejects_truncated() {
        assert!(BigramLM::from_bytes(Vec::new(), PathBuf::from("<test>")).is_err());
    }
}
