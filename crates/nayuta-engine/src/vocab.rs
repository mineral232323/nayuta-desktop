//! `model/vocab.txt` character vocabulary with per-character NFKC normalization.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::error::{EngineError, Result};

/// Character → token id vocabulary.
#[derive(Clone)]
pub struct CharVocab {
    map: HashMap<String, i64>,
    source: PathBuf,
    pad: i64,
    unk: i64,
    cls: i64,
    sep: i64,
}

impl fmt::Debug for CharVocab {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CharVocab")
            .field("source", &self.source)
            .field("size", &self.map.len())
            .finish()
    }
}

impl CharVocab {
    /// Loads `model/vocab.txt` (one token per line; line number = token id).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let bytes = std::fs::read(&path).map_err(|e| EngineError::io(&path, e))?;
        Self::from_bytes(&bytes, path)
    }

    /// Parses vocabulary bytes.
    pub fn from_bytes(bytes: &[u8], source: PathBuf) -> Result<Self> {
        let text = String::from_utf8_lossy(bytes);
        let mut map: HashMap<String, i64> = HashMap::with_capacity(8192);
        for (i, line) in text.lines().enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            map.insert(line.to_string(), i as i64);
        }
        if map.is_empty() {
            return Err(EngineError::BadHeader {
                kind: "vocab",
                detail: "empty vocabulary".to_string(),
            });
        }
        let pad = map.get("[PAD]").copied().unwrap_or(0);
        let unk = map.get("[UNK]").copied().unwrap_or(0);
        let cls = map.get("[CLS]").copied().unwrap_or(1);
        let sep = map.get("[SEP]").copied().unwrap_or(2);
        Ok(CharVocab {
            map,
            source,
            pad,
            unk,
            cls,
            sep,
        })
    }

    /// Number of tokens.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the vocabulary is empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Where this vocabulary was loaded from.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// `[PAD]` id.
    pub fn pad(&self) -> i64 {
        self.pad
    }

    /// `[UNK]` id.
    pub fn unk(&self) -> i64 {
        self.unk
    }

    /// `[CLS]` id.
    pub fn cls(&self) -> i64 {
        self.cls
    }

    /// `[SEP]` id.
    pub fn sep(&self) -> i64 {
        self.sep
    }

    /// Encodes `text` one character per token.
    ///
    /// Each character is normalized with NFKC; when the NFKC form is exactly one character
    /// that form is looked up, otherwise the original character is used. Unmapped characters
    /// become `[UNK]`. The token count always equals the character count.
    pub fn encode(&self, text: &str) -> Vec<i64> {
        text.chars().map(|ch| self.encode_char(ch)).collect()
    }

    fn encode_char(&self, ch: char) -> i64 {
        let normalized: String = ch.to_string().nfkc().collect();
        if normalized.chars().count() == 1 {
            self.map
                .get(normalized.as_str())
                .copied()
                .unwrap_or(self.unk)
        } else {
            self.lookup_char(ch)
        }
    }

    fn lookup_char(&self, ch: char) -> i64 {
        let mut buf = [0u8; 4];
        self.map
            .get(ch.encode_utf8(&mut buf))
            .copied()
            .unwrap_or(self.unk)
    }

    /// Single-character lookup without normalization.
    pub fn id_of(&self, token: &str) -> Option<i64> {
        self.map.get(token).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab() -> CharVocab {
        let text = "[PAD]\n[UNK]\n[CLS]\n[SEP]\nき\nょ\nう\nは\nカ\nA\n~\n";
        CharVocab::from_bytes(text.as_bytes(), PathBuf::from("<test>")).unwrap()
    }

    #[test]
    fn special_tokens() {
        let v = vocab();
        assert_eq!(v.pad(), 0);
        assert_eq!(v.unk(), 1);
        assert_eq!(v.cls(), 2);
        assert_eq!(v.sep(), 3);
        assert_eq!(v.len(), 11);
    }

    #[test]
    fn encode_keeps_one_token_per_char() {
        let v = vocab();
        let ids = v.encode("きょうは");
        assert_eq!(ids.len(), 4);
        assert_eq!(ids, vec![4, 5, 6, 7]);
        assert_eq!(v.encode("").len(), 0);
    }

    #[test]
    fn nfkc_normalizes_single_chars() {
        let v = vocab();
        // Full-width Ａ (U+FF21) NFKC-normalizes to ASCII "A", mapped to id 9.
        assert_eq!(v.encode("Ａ"), vec![9]);
        // Half-width ｶ (U+FF76) normalizes to カ, mapped to id 8.
        assert_eq!(v.encode("ｶ"), vec![8]);
        // ～ (U+FF5E) normalizes to ASCII "~", mapped to id 10.
        assert_eq!(v.encode("～"), vec![10]);
        // A multi-character NFKC expansion (㍿ → 株式会社) is looked up as the original char and
        // therefore becomes [UNK], keeping the 1:1 character/token mapping.
        assert_eq!(v.encode("㍿"), vec![v.unk()]);
        assert_eq!(v.encode("き㍿う").len(), 3);
    }

    #[test]
    fn unmapped_is_unk() {
        let v = vocab();
        assert_eq!(v.encode("ぬ"), vec![v.unk()]);
        assert_eq!(v.id_of("き"), Some(4));
        assert_eq!(v.id_of("ぬ"), None);
    }

    #[test]
    fn empty_vocab_is_rejected() {
        assert!(CharVocab::from_bytes(b"", PathBuf::from("<test>")).is_err());
    }
}
