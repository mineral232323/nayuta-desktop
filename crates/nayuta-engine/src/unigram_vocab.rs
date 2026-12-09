//! `model/unigram_vocab.tsv` SentencePiece Unigram subword vocabulary.
//!
//! Matches `UnigramVocab.kt` and `tokenizers`' `Unigram` implementation:
//! - ASCII space (`' '`) is replaced with metaspace `'▁'` (`U+2581`).
//! - Viterbi segmentation maximizes the sum of piece log-probabilities.
//! - Unknown codepoints fall back to `min_score - 10.0` and expand into `<0xXX>` UTF-8 byte
//!   tokens (`byte_fallback`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{EngineError, Result};

const METASPACE: char = '\u{2581}';
const UNK_PENALTY: f64 = 10.0;

#[derive(Debug)]
struct UnigramTrie {
    child_off: Vec<u32>,
    child_cp: Vec<char>,
    child_node: Vec<u32>,
    token_id: Vec<i32>,
    token_score: Vec<f32>,
    byte_ids: [i32; 256],
    unk_score: f64,
    size: usize,
    source: PathBuf,
}

/// Subword (`SentencePiece` Unigram) → token id vocabulary.
#[derive(Clone, Debug)]
pub struct UnigramVocab {
    trie: Arc<UnigramTrie>,
    cls: i64,
    sep: i64,
    pad: i64,
    mask: i64,
    unk: i64,
}

impl UnigramVocab {
    /// Loads `model/unigram_vocab.tsv` (`<piece>\t<score>` per line; line index = token id).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let bytes = std::fs::read(&path).map_err(|e| EngineError::io(&path, e))?;
        Self::from_bytes(&bytes, path)
    }

    /// Parses TSV vocabulary bytes.
    pub fn from_bytes(bytes: &[u8], source: PathBuf) -> Result<Self> {
        let text = std::str::from_utf8(bytes).map_err(|e| EngineError::BadHeader {
            kind: "unigram_vocab",
            detail: format!("invalid UTF-8: {e}"),
        })?;

        let mut pieces: Vec<Vec<char>> = Vec::with_capacity(102_400);
        let mut scores: Vec<f32> = Vec::with_capacity(102_400);
        let mut specials: HashMap<&str, i64> = HashMap::with_capacity(8);

        for raw_line in text.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() {
                continue;
            }
            let Some(tab) = line.rfind('\t') else {
                return Err(EngineError::BadHeader {
                    kind: "unigram_vocab",
                    detail: format!("malformed line (missing tab): {line}"),
                });
            };
            if tab == 0 || tab >= line.len() - 1 {
                return Err(EngineError::BadHeader {
                    kind: "unigram_vocab",
                    detail: format!("malformed line: {line}"),
                });
            }
            let piece = &line[..tab];
            let score: f32 = line[tab + 1..].parse().map_err(|e| EngineError::BadHeader {
                kind: "unigram_vocab",
                detail: format!("invalid score in line `{line}`: {e}"),
            })?;
            let id = pieces.len() as i64;
            if matches!(piece, "<s>" | "</s>" | "<pad>" | "<mask>" | "<unk>") {
                specials.insert(piece, id);
            }
            pieces.push(piece.chars().collect());
            scores.push(score);
        }

        if pieces.is_empty() {
            return Err(EngineError::BadHeader {
                kind: "unigram_vocab",
                detail: "empty unigram vocabulary".to_string(),
            });
        }

        let trie = build_trie(&pieces, &scores, source)?;
        Ok(UnigramVocab {
            trie: Arc::new(trie),
            cls: specials.get("<s>").copied().unwrap_or(1),
            sep: specials.get("</s>").copied().unwrap_or(2),
            pad: specials.get("<pad>").copied().unwrap_or(3),
            mask: specials.get("<mask>").copied().unwrap_or(5),
            unk: specials.get("<unk>").copied().unwrap_or(0),
        })
    }

    /// Returns a shallow clone sharing the underlying trie with overridden special token ids.
    pub fn with_special_tokens(
        &self,
        cls: i64,
        sep: i64,
        pad: i64,
        mask: i64,
        unk: i64,
    ) -> Self {
        UnigramVocab {
            trie: Arc::clone(&self.trie),
            cls,
            sep,
            pad,
            mask,
            unk,
        }
    }

    /// Number of tokens in the vocabulary.
    pub fn len(&self) -> usize {
        self.trie.size
    }

    /// Whether the vocabulary is empty.
    pub fn is_empty(&self) -> bool {
        self.trie.size == 0
    }

    /// Where this vocabulary was loaded from.
    pub fn source(&self) -> &Path {
        &self.trie.source
    }

    /// `<s>` / CLS token id.
    pub fn cls(&self) -> i64 {
        self.cls
    }

    /// `</s>` / SEP token id.
    pub fn sep(&self) -> i64 {
        self.sep
    }

    /// `<pad>` token id.
    pub fn pad(&self) -> i64 {
        self.pad
    }

    /// `<mask>` token id.
    pub fn mask(&self) -> i64 {
        self.mask
    }

    /// `<unk>` token id.
    pub fn unk(&self) -> i64 {
        self.unk
    }

    /// Encodes `text` into subword token ids without special tokens.
    pub fn encode(&self, text: &str) -> Vec<i64> {
        if text.is_empty() {
            return Vec::new();
        }
        let cps: Vec<char> = text
            .chars()
            .map(|c| if c == ' ' { METASPACE } else { c })
            .collect();
        self.encode_codepoints(&cps)
    }

    /// Encodes the trailing context, truncated to at most `max_ctx` subword tokens.
    ///
    /// Keeps up to `max(2 * max_ctx, max_ctx)` trailing codepoints before Viterbi segmentation,
    /// then trims the resulting token sequence to its trailing `max_ctx` ids.
    pub fn encode_context(&self, ctx: &str, max_ctx: usize) -> Vec<i64> {
        if ctx.is_empty() || max_ctx == 0 {
            return Vec::new();
        }
        let keep = max_ctx.saturating_mul(2).max(max_ctx);
        let cps: Vec<char> = ctx
            .chars()
            .map(|c| if c == ' ' { METASPACE } else { c })
            .collect();
        let tail = if cps.len() > keep {
            &cps[cps.len() - keep..]
        } else {
            &cps[..]
        };
        let ids = self.encode_codepoints(tail);
        if ids.len() > max_ctx {
            ids[ids.len() - max_ctx..].to_vec()
        } else {
            ids
        }
    }

    /// Encodes the leading right context, truncated to at most `max_right_ctx` subword tokens.
    ///
    /// Keeps up to `max(2 * max_right_ctx, max_right_ctx)` leading codepoints before Viterbi
    /// segmentation, then trims the resulting token sequence to its leading `max_right_ctx` ids.
    /// Mirrors Android's `UnigramVocab.encodeRightContext` / `surface_refiner.encode_right_ctx`.
    pub fn encode_right_context(&self, right_ctx: &str, max_right_ctx: usize) -> Vec<i64> {
        if right_ctx.is_empty() || max_right_ctx == 0 {
            return Vec::new();
        }
        let keep = max_right_ctx.saturating_mul(2).max(max_right_ctx);
        let cps: Vec<char> = right_ctx
            .chars()
            .map(|c| if c == ' ' { METASPACE } else { c })
            .collect();
        let head = if cps.len() > keep { &cps[..keep] } else { &cps[..] };
        let ids = self.encode_codepoints(head);
        if ids.len() > max_right_ctx {
            ids[..max_right_ctx].to_vec()
        } else {
            ids
        }
    }

    fn encode_codepoints(&self, cps: &[char]) -> Vec<i64> {
        let n = cps.len();
        if n == 0 {
            return Vec::new();
        }

        let mut best = vec![f64::NEG_INFINITY; n + 1];
        let mut back = vec![-1isize; n + 1];
        let mut best_id = vec![-1i32; n + 1];
        best[0] = 0.0;

        for i in 0..n {
            if best[i] == f64::NEG_INFINITY {
                continue;
            }
            let mut node = 0usize;
            let mut matched = false;
            for (j, &cp) in cps.iter().enumerate().skip(i) {
                let Some(next) = self.child_at(node, cp) else {
                    break;
                };
                node = next;
                let id = self.trie.token_id[node];
                if id < 0 {
                    continue;
                }
                matched = true;
                let score = best[i] + self.trie.token_score[node] as f64;
                if score > best[j + 1] {
                    best[j + 1] = score;
                    back[j + 1] = i as isize;
                    best_id[j + 1] = id;
                }
            }
            if !matched {
                let score = best[i] + self.trie.unk_score;
                if score > best[i + 1] {
                    best[i + 1] = score;
                    back[i + 1] = i as isize;
                    best_id[i + 1] = -1;
                }
            }
        }

        // Backtrack in reverse; push each chunk reversed so a single final reverse restores order.
        let mut out = Vec::with_capacity(n);
        let mut pos = n;
        while pos > 0 {
            let start = back[pos];
            if start < 0 {
                break;
            }
            let start = start as usize;
            let id = best_id[pos];
            if id >= 0 {
                out.push(id as i64);
            } else {
                let mut utf8 = [0u8; 4];
                let bytes = cps[start].encode_utf8(&mut utf8).as_bytes();
                for &b in bytes.iter().rev() {
                    let bid = self.trie.byte_ids[b as usize];
                    out.push(if bid >= 0 { bid as i64 } else { self.unk });
                }
            }
            pos = start;
        }
        out.reverse();
        out
    }

    fn child_at(&self, node: usize, cp: char) -> Option<usize> {
        let lo = self.trie.child_off[node] as usize;
        let hi = self.trie.child_off[node + 1] as usize;
        self.trie.child_cp[lo..hi]
            .binary_search(&cp)
            .ok()
            .map(|idx| self.trie.child_node[lo + idx] as usize)
    }
}

fn build_trie(pieces: &[Vec<char>], scores: &[f32], source: PathBuf) -> Result<UnigramTrie> {
    let n = pieces.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| pieces[a].cmp(&pieces[b]));

    let max_nodes = 1 + pieces.iter().map(Vec::len).sum::<usize>();
    if max_nodes > u32::MAX as usize {
        return Err(EngineError::BadHeader {
            kind: "unigram_vocab",
            detail: "vocabulary exceeds u32 trie node capacity".to_string(),
        });
    }

    let mut edge_parent: Vec<u32> = Vec::with_capacity(max_nodes);
    let mut edge_cp: Vec<char> = Vec::with_capacity(max_nodes);
    let mut edge_child: Vec<u32> = Vec::with_capacity(max_nodes);
    let mut node_token: Vec<i32> = vec![-1; max_nodes];
    let mut node_score: Vec<f32> = vec![0.0; max_nodes];

    let max_piece_len = pieces.iter().map(Vec::len).max().unwrap_or(0);
    let mut stack = vec![0u32; max_piece_len + 1];
    let mut node_count = 1u32;
    let mut prev: &[char] = &[];

    for idx in order {
        let cps = &pieces[idx];
        let limit = prev.len().min(cps.len());
        let mut l = 0usize;
        while l < limit && prev[l] == cps[l] {
            l += 1;
        }
        let mut node = stack[l];
        for (d, &cp) in cps.iter().enumerate().skip(l) {
            let child = node_count;
            node_count += 1;
            edge_parent.push(node);
            edge_cp.push(cp);
            edge_child.push(child);
            stack[d + 1] = child;
            node = child;
        }
        node_token[node as usize] = idx as i32;
        node_score[node as usize] = scores[idx];
        prev = cps;
    }

    let node_count = node_count as usize;
    let edge_count = edge_parent.len();
    let mut child_off = vec![0u32; node_count + 1];
    for &p in &edge_parent {
        child_off[p as usize + 1] += 1;
    }
    for i in 1..=node_count {
        child_off[i] += child_off[i - 1];
    }
    let mut cursor = child_off.clone();
    let mut child_cp = vec!['\0'; edge_count];
    let mut child_node = vec![0u32; edge_count];
    for e in 0..edge_count {
        let p = edge_parent[e] as usize;
        let at = cursor[p] as usize;
        cursor[p] += 1;
        child_cp[at] = edge_cp[e];
        child_node[at] = edge_child[e];
    }
    node_token.truncate(node_count);
    node_score.truncate(node_count);

    let mut byte_ids = [-1i32; 256];
    for (i, piece) in pieces.iter().enumerate() {
        if let Some(byte) = parse_byte_piece(piece) {
            byte_ids[byte as usize] = i as i32;
        }
    }

    let min_score = scores
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    let unk_score = (min_score as f64) - UNK_PENALTY;

    Ok(UnigramTrie {
        child_off,
        child_cp,
        child_node,
        token_id: node_token,
        token_score: node_score,
        byte_ids,
        unk_score,
        size: n,
        source,
    })
}

fn parse_byte_piece(piece: &[char]) -> Option<u8> {
    if piece.len() != 6 || piece[0] != '<' || piece[1] != '0' || piece[2] != 'x' || piece[5] != '>' {
        return None;
    }
    let hi = piece[3].to_digit(16)?;
    let lo = piece[4].to_digit(16)?;
    Some(((hi << 4) | lo) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini_vocab() -> UnigramVocab {
        let tsv = "\
<unk>\t0
<s>\t0
</s>\t0
<pad>\t0
[SEP]\t0
<mask>\t0
<0xE6>\t-12.0
<0x9C>\t-12.0
<0xAA>\t-12.0
▁\t-3.0
日本\t-2.0
語\t-4.0
日本語\t-1.5
a\t-5.0
b\t-5.0
";
        UnigramVocab::from_bytes(tsv.as_bytes(), PathBuf::from("<test>")).unwrap()
    }

    #[test]
    fn parses_specials_and_prefers_higher_viterbi_score() {
        let v = mini_vocab();
        assert_eq!(v.unk(), 0);
        assert_eq!(v.cls(), 1);
        assert_eq!(v.sep(), 2);
        assert_eq!(v.pad(), 3);
        assert_eq!(v.mask(), 5);
        assert_eq!(v.len(), 15);
        assert!(!v.is_empty());

        assert_eq!(v.encode(""), Vec::<i64>::new());
        // "日本語" (-1.5) beats "日本" + "語" (-2.0 + -4.0 = -6.0)
        assert_eq!(v.encode("日本語"), vec![12]);
        // Space maps to metaspace '▁' (id 9)
        assert_eq!(v.encode(" 日本語"), vec![9, 12]);
        assert_eq!(v.encode(" 日本語"), v.encode("▁日本語"));
    }

    #[test]
    fn unknown_codepoint_falls_back_to_utf8_byte_tokens() {
        let v = mini_vocab();
        // '未' = UTF-8 [0xE6, 0x9C, 0xAA] -> ids [6, 7, 8]
        assert_eq!(v.encode("a未b"), vec![13, 6, 7, 8, 14]);
    }

    #[test]
    fn context_truncation_caps_at_max_ctx_tokens() {
        let v = mini_vocab();
        // Each '未' expands to 3 byte tokens. 10 codepoints = 30 tokens -> keep last 6 tokens.
        let ctx = "未".repeat(10);
        assert_eq!(v.encode(&ctx).len(), 30);
        assert_eq!(v.encode_context(&ctx, 6), vec![6, 7, 8, 6, 7, 8]);
        assert_eq!(v.encode_context("", 6), Vec::<i64>::new());
        assert_eq!(v.encode_context("日本語", 0), Vec::<i64>::new());
    }

    #[test]
    fn with_special_tokens_shares_trie_and_overrides_ids() {
        let v = mini_vocab();
        let overridden = v.with_special_tokens(10, 11, 12, 13, 14);
        assert_eq!(overridden.cls(), 10);
        assert_eq!(overridden.sep(), 11);
        assert_eq!(overridden.pad(), 12);
        assert_eq!(overridden.mask(), 13);
        assert_eq!(overridden.unk(), 14);
        assert_eq!(overridden.encode("日本語"), v.encode("日本語"));
        assert_eq!(overridden.len(), v.len());
    }

    #[test]
    fn rejects_empty_or_malformed_tsv() {
        assert!(UnigramVocab::from_bytes(b"", PathBuf::from("<test>")).is_err());
        assert!(UnigramVocab::from_bytes(b"bad_line\n", PathBuf::from("<test>")).is_err());
        assert!(UnigramVocab::from_bytes(b"a\tnot_a_float\n", PathBuf::from("<test>")).is_err());
    }
}
