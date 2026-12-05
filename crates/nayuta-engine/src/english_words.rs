//! Case-insensitive English word list for auto-English detection and candidate suggestions.
//!
//! Combines:
//! 1. Bundled `data/en_common_words.txt` (Android Nayuta's 4,000 common English words).
//! 2. Bundled `data/en_tech_words.txt` (PC / Linux / software engineering / AI terms).
//! 3. Single-word ASCII surfaces extracted from `dict/english.tsv` (when loaded).
//! 4. Optional user-supplied `en_words.txt` in the data directory (one word per line).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use crate::english::EnglishLexicon;

const BUNDLED_COMMON: &str = include_str!("../data/en_common_words.txt");
const BUNDLED_TECH: &str = include_str!("../data/en_tech_words.txt");

/// Sorted, case-insensitive English word list supporting exact lookup and fast prefix checks.
pub struct EnglishWordList {
    /// Lowercase word → canonical surface (preserving useful casing such as `GitHub`, `API`).
    canonical: HashMap<String, String>,
    /// Sorted lowercase words for O(log N) prefix search.
    sorted_keys: Vec<String>,
}

impl fmt::Debug for EnglishWordList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnglishWordList")
            .field("words", &self.sorted_keys.len())
            .finish()
    }
}

impl EnglishWordList {
    /// Builds the default word list from the bundled common + tech lists, optional
    /// [`EnglishLexicon`] surfaces, and optional user file (`<data_dir>/en_words.txt`).
    pub fn build(lexicon: Option<&EnglishLexicon>, user_file: Option<&Path>) -> Self {
        let mut canonical: HashMap<String, String> = HashMap::with_capacity(20_000);
        // Load order determines preferred canonical casing when duplicates exist:
        // english.tsv first (often has proper nouns like `Android`, `GitHub`), then common,
        // then tech, then user file overriding earlier entries.
        if let Some(lex) = lexicon {
            for surface in lex.values() {
                insert_word(&mut canonical, surface, false);
            }
        }
        load_lines(&mut canonical, BUNDLED_COMMON, false);
        load_lines(&mut canonical, BUNDLED_TECH, false);
        if let Some(path) = user_file {
            if let Ok(text) = std::fs::read_to_string(path) {
                load_lines(&mut canonical, &text, true);
            }
        }
        Self::from_map(canonical)
    }

    /// Builds a word list from raw words (useful for unit tests).
    pub fn from_words<I, S>(words: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut canonical = HashMap::new();
        for w in words {
            insert_word(&mut canonical, w.as_ref(), true);
        }
        Self::from_map(canonical)
    }

    fn from_map(canonical: HashMap<String, String>) -> Self {
        let mut sorted_keys: Vec<String> = canonical.keys().cloned().collect();
        sorted_keys.sort();
        EnglishWordList {
            canonical,
            sorted_keys,
        }
    }

    /// Number of distinct words.
    pub fn len(&self) -> usize {
        self.sorted_keys.len()
    }

    /// Whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.sorted_keys.is_empty()
    }

    /// Exact case-insensitive lookup, returning the canonical spelling.
    pub fn lookup(&self, word: &str) -> Option<&str> {
        if word.is_empty() || !word.is_ascii() {
            return None;
        }
        let lower = word.to_ascii_lowercase();
        self.canonical.get(&lower).map(String::as_str)
    }

    /// Whether any word in the list starts with `prefix` (case-insensitive).
    pub fn has_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() || !prefix.is_ascii() {
            return false;
        }
        let lower = prefix.to_ascii_lowercase();
        let idx = self.sorted_keys.partition_point(|k| k.as_str() < lower.as_str());
        self.sorted_keys
            .get(idx)
            .is_some_and(|candidate| candidate.starts_with(&lower))
    }
}

fn load_lines(map: &mut HashMap<String, String>, text: &str, overwrite: bool) {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        insert_word(map, trimmed, overwrite);
    }
}

fn insert_word(map: &mut HashMap<String, String>, raw: &str, overwrite: bool) {
    let word = raw.trim();
    if word.len() < 2 || !word.is_ascii() {
        return;
    }
    // Single token words only (letters, digits, hyphen, underscore, apostrophe).
    if !word
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\''))
    {
        return;
    }
    if !word.bytes().any(|b| b.is_ascii_alphabetic()) {
        return;
    }
    let lower = word.to_ascii_lowercase();
    if overwrite || !map.contains_key(&lower) {
        map.insert(lower, word.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_wordlist_covers_common_and_tech_terms() {
        let list = EnglishWordList::build(None, None);
        assert!(list.len() > 4_000, "expected >4000 words, got {}", list.len());
        for word in [
            "hello", "world", "rust", "cmake", "linux", "git", "github", "python", "docker",
            "cargo", "http", "json", "yaml", "sudo", "fcitx5", "ibus", "onnx", "bert",
        ] {
            assert!(list.lookup(word).is_some(), "missing {word}");
        }
        assert!(list.has_prefix("cmak"));
        assert!(list.has_prefix("fcit"));
        assert!(!list.has_prefix("zzzzxq"));
    }

    #[test]
    fn user_file_extends_and_overrides_canonical_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("en_words.txt");
        std::fs::write(&path, "# custom\nNayutaDesktop\nmytool\n").unwrap();

        let list = EnglishWordList::build(None, Some(&path));
        assert_eq!(list.lookup("nayutadesktop"), Some("NayutaDesktop"));
        assert_eq!(list.lookup("mytool"), Some("mytool"));
    }
}
