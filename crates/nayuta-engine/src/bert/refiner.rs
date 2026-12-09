//! Stage-2 non-autoregressive surface refiner (`model/surface_refiner.onnx`, optional).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ort::session::builder::GraphOptimizationLevel;
use ort::session::{OutputSelector, RunOptions, Session, SessionInputValue};
use ort::value::Tensor;

use crate::bert::{environment, ort_error, DEFAULT_INTRA_THREADS};
use crate::error::{EngineError, Result};
use crate::unigram_vocab::UnigramVocab;
use crate::vocab::CharVocab;

/// Metadata value selecting the character vocabulary (`model/vocab.txt`).
pub const VOCAB_TYPE_CHAR: &str = "char";
/// Metadata value selecting the SentencePiece Unigram subword vocabulary (`model/unigram_vocab.tsv`).
pub const VOCAB_TYPE_SUBWORD: &str = "subword";
/// Default `gamma_cand` when the model carries no metadata.
pub const DEFAULT_GAMMA_CAND: f32 = 1.0;
/// Default `max_ctx`.
pub const DEFAULT_MAX_CTX: usize = 32;
/// Default `k`.
pub const DEFAULT_MAX_CANDIDATES: usize = 8;
/// Default `cand_len`.
pub const DEFAULT_MAX_CAND_LEN: usize = 12;
/// Default `max_read_len` (subword tokens of one segment's reading).
pub const DEFAULT_MAX_READ_LEN: usize = 16;
/// Default `max_right_ctx` (tokens of text after the cursor).
pub const DEFAULT_MAX_RIGHT_CTX: usize = 16;
/// Default Phase C path-fusion weights `(w_cost, w_head, w_err, w_cand)`.
pub const DEFAULT_PATH_W_COST: f32 = 1.0;
pub const DEFAULT_PATH_W_HEAD: f32 = 1.0;
pub const DEFAULT_PATH_W_ERR: f32 = 0.5;
pub const DEFAULT_PATH_W_CAND: f32 = 0.5;

/// Characters that end a sentence (`surface_refiner.SENT_END_CHARS`).
const SENT_END_CHARS: [char; 9] = ['。', '．', '.', '！', '!', '？', '?', '…', '\n'];

/// Encoded refiner input for one path.
#[derive(Clone, Debug)]
pub struct EncodedRefinerInput {
    pub input_ids: Vec<i64>,
    pub attention_mask: Vec<i64>,
    pub starts: Vec<i64>,
    pub ends: Vec<i64>,
    pub cand_ids: Vec<i64>,
    pub cand_mask: Vec<i64>,
    pub span_count: usize,
    pub seq_len: usize,
    /// Per-span reading tokens (`span_count * max_read_len`, zero-padded).
    pub read_ids: Vec<i64>,
    pub read_mask: Vec<i64>,
    pub max_read_len: usize,
}

/// Optional inputs for [`encode_refiner_input_full`].
#[derive(Clone, Copy, Debug)]
pub struct RefinerInputOptions<'a> {
    /// Confirmed text after the cursor (cut to `max_right_ctx` tokens).
    pub right_context: &'a str,
    pub max_right_ctx: usize,
    /// Drop the `[SEP]` between the left/right context and the spans when mid-sentence.
    pub mid_no_sep: bool,
    /// Reading of each span, used when the model carries reading embeddings.
    pub span_readings: &'a [String],
    pub max_read_len: usize,
}

impl Default for RefinerInputOptions<'_> {
    fn default() -> Self {
        RefinerInputOptions {
            right_context: "",
            max_right_ctx: DEFAULT_MAX_RIGHT_CTX,
            mid_no_sep: false,
            span_readings: &[],
            max_read_len: 0,
        }
    }
}

/// Inputs for one path of a batched Phase C forward pass.
#[derive(Clone, Debug)]
pub struct RefinerPathRequest {
    /// Adopted surface of each segment in the path.
    pub surfaces: Vec<String>,
    /// Reading of each segment (only used when the model carries reading embeddings).
    pub span_readings: Vec<String>,
    /// Candidate surfaces per segment (`[spans][k]`).
    pub candidates: Vec<Vec<String>>,
}

impl RefinerPathRequest {
    /// Builds a request without readings.
    pub fn new(surfaces: Vec<String>, candidates: Vec<Vec<String>>) -> Self {
        RefinerPathRequest {
            surfaces,
            span_readings: Vec::new(),
            candidates,
        }
    }
}

/// Refiner output: `p_err(w)`, per-candidate logits, path logit and raw error logits.
#[derive(Clone, Debug)]
pub struct RefinerOutput {
    pub err_probs: Vec<f32>,
    pub cand_logits: Vec<Vec<f32>>,
    /// Phase C `path_logit` (`0.0` when the model has no path head).
    pub path_logit: f32,
    /// Raw `err_logits` per segment, used to fuse `log σ(-err)` exactly.
    pub err_logits: Vec<f32>,
}

impl RefinerOutput {
    pub fn empty() -> Self {
        RefinerOutput {
            err_probs: Vec::new(),
            cand_logits: Vec::new(),
            path_logit: 0.0,
            err_logits: Vec::new(),
        }
    }
}

/// Vocabulary used by [`SurfaceRefiner`] (`char` or `subword`).
#[derive(Clone, Debug)]
pub enum RefinerVocab {
    Char(CharVocab),
    Subword(UnigramVocab),
}

trait RefinerVocabLike {
    fn cls(&self) -> i64;
    fn sep(&self) -> i64;
    fn pad(&self) -> i64;
    fn unk(&self) -> i64;
    fn encode(&self, text: &str) -> Vec<i64>;
    fn encode_ctx(&self, ctx: &str, max_ctx: usize) -> Vec<i64>;

    /// Encodes the leading right context, truncated to `max_right_ctx` tokens (characters for the
    /// character vocabulary).
    fn encode_right_ctx(&self, right_ctx: &str, max_right_ctx: usize) -> Vec<i64> {
        if right_ctx.is_empty() || max_right_ctx == 0 {
            return Vec::new();
        }
        let head: String = right_ctx.chars().take(max_right_ctx).collect();
        self.encode(&head)
    }
}

impl RefinerVocabLike for CharVocab {
    fn cls(&self) -> i64 {
        CharVocab::cls(self)
    }

    fn sep(&self) -> i64 {
        CharVocab::sep(self)
    }

    fn pad(&self) -> i64 {
        CharVocab::pad(self)
    }

    fn unk(&self) -> i64 {
        CharVocab::unk(self)
    }

    fn encode(&self, text: &str) -> Vec<i64> {
        CharVocab::encode(self, text)
    }

    fn encode_ctx(&self, ctx: &str, max_ctx: usize) -> Vec<i64> {
        if ctx.is_empty() || max_ctx == 0 {
            return Vec::new();
        }
        CharVocab::encode(self, &super::tail_chars(ctx, max_ctx))
    }
}

impl RefinerVocabLike for UnigramVocab {
    fn cls(&self) -> i64 {
        UnigramVocab::cls(self)
    }

    fn sep(&self) -> i64 {
        UnigramVocab::sep(self)
    }

    fn pad(&self) -> i64 {
        UnigramVocab::pad(self)
    }

    fn unk(&self) -> i64 {
        UnigramVocab::unk(self)
    }

    fn encode(&self, text: &str) -> Vec<i64> {
        UnigramVocab::encode(self, text)
    }

    fn encode_ctx(&self, ctx: &str, max_ctx: usize) -> Vec<i64> {
        UnigramVocab::encode_context(self, ctx, max_ctx)
    }

    fn encode_right_ctx(&self, right_ctx: &str, max_right_ctx: usize) -> Vec<i64> {
        UnigramVocab::encode_right_context(self, right_ctx, max_right_ctx)
    }
}

impl RefinerVocabLike for RefinerVocab {
    fn cls(&self) -> i64 {
        match self {
            RefinerVocab::Char(v) => v.cls(),
            RefinerVocab::Subword(v) => v.cls(),
        }
    }

    fn sep(&self) -> i64 {
        match self {
            RefinerVocab::Char(v) => v.sep(),
            RefinerVocab::Subword(v) => v.sep(),
        }
    }

    fn pad(&self) -> i64 {
        match self {
            RefinerVocab::Char(v) => v.pad(),
            RefinerVocab::Subword(v) => v.pad(),
        }
    }

    fn unk(&self) -> i64 {
        match self {
            RefinerVocab::Char(v) => v.unk(),
            RefinerVocab::Subword(v) => v.unk(),
        }
    }

    fn encode(&self, text: &str) -> Vec<i64> {
        match self {
            RefinerVocab::Char(v) => v.encode(text),
            RefinerVocab::Subword(v) => v.encode(text),
        }
    }

    fn encode_ctx(&self, ctx: &str, max_ctx: usize) -> Vec<i64> {
        match self {
            RefinerVocab::Char(v) => v.encode_ctx(ctx, max_ctx),
            RefinerVocab::Subword(v) => v.encode_context(ctx, max_ctx),
        }
    }

    fn encode_right_ctx(&self, right_ctx: &str, max_right_ctx: usize) -> Vec<i64> {
        match self {
            RefinerVocab::Char(v) => v.encode_right_ctx(right_ctx, max_right_ctx),
            RefinerVocab::Subword(v) => v.encode_right_context(right_ctx, max_right_ctx),
        }
    }
}

/// Builds the sentence-level refiner input using a character vocabulary.
///
/// `[CLS] + encode(context tail) + [SEP] + s_0 ... s_{W-1} + [SEP]`. Empty segments get a
/// single `[UNK]` token so `1 <= starts[w] < ends[w] <= seq_len - 1` always holds.
#[allow(clippy::too_many_arguments)]
pub fn encode_refiner_input(
    vocab: &CharVocab,
    context: &str,
    surfaces: &[String],
    candidates: &[Vec<String>],
    max_ctx: usize,
    max_candidates: usize,
    max_cand_len: usize,
) -> EncodedRefinerInput {
    encode_refiner_input_impl(
        vocab,
        context,
        surfaces,
        candidates,
        max_ctx,
        max_candidates,
        max_cand_len,
        RefinerInputOptions::default(),
    )
}

/// Builds the sentence-level refiner input using either a character or subword vocabulary.
#[allow(clippy::too_many_arguments)]
pub fn encode_refiner_input_with_vocab(
    vocab: &RefinerVocab,
    context: &str,
    surfaces: &[String],
    candidates: &[Vec<String>],
    max_ctx: usize,
    max_candidates: usize,
    max_cand_len: usize,
) -> EncodedRefinerInput {
    encode_refiner_input_impl(
        vocab,
        context,
        surfaces,
        candidates,
        max_ctx,
        max_candidates,
        max_cand_len,
        RefinerInputOptions::default(),
    )
}

/// Builds the sentence-level refiner input with right context, mid-sentence `[SEP]` rules and
/// per-span reading tokens (Android v0.2.23 Phase B).
#[allow(clippy::too_many_arguments)]
pub fn encode_refiner_input_full(
    vocab: &RefinerVocab,
    context: &str,
    surfaces: &[String],
    candidates: &[Vec<String>],
    max_ctx: usize,
    max_candidates: usize,
    max_cand_len: usize,
    options: RefinerInputOptions<'_>,
) -> EncodedRefinerInput {
    encode_refiner_input_impl(
        vocab,
        context,
        surfaces,
        candidates,
        max_ctx,
        max_candidates,
        max_cand_len,
        options,
    )
}

fn is_sent_end(c: char) -> bool {
    SENT_END_CHARS.contains(&c)
}

#[allow(clippy::too_many_arguments)]
fn encode_refiner_input_impl<V: RefinerVocabLike + ?Sized>(
    vocab: &V,
    context: &str,
    surfaces: &[String],
    candidates: &[Vec<String>],
    max_ctx: usize,
    max_candidates: usize,
    max_cand_len: usize,
    options: RefinerInputOptions<'_>,
) -> EncodedRefinerInput {
    let mut seq: Vec<i64> = Vec::with_capacity(32);
    seq.push(vocab.cls());
    let ctx_ids = if context.is_empty() {
        Vec::new()
    } else {
        vocab.encode_ctx(context, max_ctx)
    };
    seq.extend(ctx_ids.iter().copied());
    let left_is_sent_end = context.trim_end().chars().next_back().is_some_and(is_sent_end);
    // Mid-sentence contexts are joined directly to the spans to keep a single BERT sequence.
    if !options.mid_no_sep || ctx_ids.is_empty() || left_is_sent_end {
        seq.push(vocab.sep());
    }

    let span_count = surfaces.len();
    let mut starts = vec![0i64; span_count];
    let mut ends = vec![0i64; span_count];
    for (w, surface) in surfaces.iter().enumerate() {
        starts[w] = seq.len() as i64;
        let ids = vocab.encode(surface);
        if ids.is_empty() {
            seq.push(vocab.unk());
        } else {
            seq.extend(ids);
        }
        ends[w] = seq.len() as i64;
    }
    if !options.right_context.is_empty() {
        let right_ids = vocab.encode_right_ctx(options.right_context, options.max_right_ctx);
        let right_is_sent_end = options.right_context.trim_start().chars().next().is_some_and(is_sent_end);
        if !options.mid_no_sep || right_is_sent_end {
            seq.push(vocab.sep());
        }
        seq.extend(right_ids);
    }
    seq.push(vocab.sep());

    let per_span = max_candidates * max_cand_len;
    let mut cand_ids = vec![vocab.pad(); span_count * per_span];
    let mut cand_mask = vec![0i64; span_count * per_span];
    for w in 0..span_count {
        let Some(cands) = candidates.get(w) else {
            continue;
        };
        for (j, cand) in cands.iter().take(max_candidates).enumerate() {
            let ids = vocab.encode(cand);
            if ids.is_empty() {
                continue;
            }
            let base = (w * max_candidates + j) * max_cand_len;
            for (t, id) in ids.iter().take(max_cand_len).enumerate() {
                cand_ids[base + t] = *id;
                cand_mask[base + t] = 1;
            }
        }
    }

    let read_len = options.max_read_len;
    let mut read_ids = vec![0i64; span_count * read_len];
    let mut read_mask = vec![0i64; span_count * read_len];
    if read_len > 0 && !options.span_readings.is_empty() {
        for (w, reading) in options.span_readings.iter().take(span_count).enumerate() {
            if reading.is_empty() {
                continue;
            }
            let ids = vocab.encode(reading);
            let base = w * read_len;
            for (t, id) in ids.iter().take(read_len).enumerate() {
                read_ids[base + t] = *id;
                read_mask[base + t] = 1;
            }
        }
    }

    let seq_len = seq.len();
    EncodedRefinerInput {
        input_ids: seq,
        attention_mask: vec![1i64; seq_len],
        starts,
        ends,
        cand_ids,
        cand_mask,
        span_count,
        seq_len,
        read_ids,
        read_mask,
        max_read_len: read_len,
    }
}

/// One padded batch of refiner inputs (`collate_samples` in the training script).
#[derive(Clone, Debug)]
pub struct CollatedRefinerBatch {
    pub batch_size: usize,
    pub max_seq_len: usize,
    pub max_spans: usize,
    pub max_read_len: usize,
    pub input_ids: Vec<i64>,
    pub attention_mask: Vec<i64>,
    pub starts: Vec<i64>,
    pub ends: Vec<i64>,
    pub cand_ids: Vec<i64>,
    pub cand_mask: Vec<i64>,
    pub read_ids: Vec<i64>,
    pub read_mask: Vec<i64>,
}

/// Pads several encoded paths into a single batch.
pub fn collate_refiner_batch(
    entries: &[EncodedRefinerInput],
    max_candidates: usize,
    max_cand_len: usize,
    max_read_len: usize,
    pad: i64,
) -> CollatedRefinerBatch {
    let b = entries.len();
    let l = entries.iter().map(|e| e.seq_len).max().unwrap_or(1).max(1);
    let w = entries.iter().map(|e| e.span_count).max().unwrap_or(1).max(1);
    let k = max_candidates;
    let s = max_cand_len;
    let r = max_read_len;

    let mut input_ids = vec![pad; b * l];
    let mut attention_mask = vec![0i64; b * l];
    let mut starts = vec![0i64; b * w];
    let mut ends = vec![0i64; b * w];
    let cand_stride = k * s;
    let mut cand_ids = vec![pad; b * w * cand_stride];
    let mut cand_mask = vec![0i64; b * w * cand_stride];
    let mut read_ids = vec![0i64; b * w * r];
    let mut read_mask = vec![0i64; b * w * r];

    for (bi, e) in entries.iter().enumerate() {
        let copy = e.input_ids.len().min(l);
        input_ids[bi * l..bi * l + copy].copy_from_slice(&e.input_ids[..copy]);
        let copy = e.attention_mask.len().min(l);
        attention_mask[bi * l..bi * l + copy].copy_from_slice(&e.attention_mask[..copy]);
        let spans = e.span_count.min(w);
        starts[bi * w..bi * w + spans].copy_from_slice(&e.starts[..spans]);
        ends[bi * w..bi * w + spans].copy_from_slice(&e.ends[..spans]);
        if spans > 0 && !e.cand_ids.is_empty() {
            let n = (spans * cand_stride).min(e.cand_ids.len());
            cand_ids[bi * w * cand_stride..bi * w * cand_stride + n]
                .copy_from_slice(&e.cand_ids[..n]);
            cand_mask[bi * w * cand_stride..bi * w * cand_stride + n]
                .copy_from_slice(&e.cand_mask[..n]);
        }
        if r > 0 && spans > 0 && e.max_read_len > 0 && !e.read_ids.is_empty() {
            let copy_r = r.min(e.max_read_len);
            for wi in 0..spans {
                let src = wi * e.max_read_len;
                if src + copy_r > e.read_ids.len() {
                    break;
                }
                let dst = (bi * w + wi) * r;
                read_ids[dst..dst + copy_r].copy_from_slice(&e.read_ids[src..src + copy_r]);
                read_mask[dst..dst + copy_r].copy_from_slice(&e.read_mask[src..src + copy_r]);
            }
        }
    }

    CollatedRefinerBatch {
        batch_size: b,
        max_seq_len: l,
        max_spans: w,
        max_read_len: r,
        input_ids,
        attention_mask,
        starts,
        ends,
        cand_ids,
        cand_mask,
        read_ids,
        read_mask,
    }
}


/// Stage-2 refiner session plus its metadata-derived parameters.
pub struct SurfaceRefiner {
    session: Mutex<Session>,
    vocab: RefinerVocab,
    vocab_type: String,
    gamma_cand: f32,
    max_ctx: usize,
    max_candidates: usize,
    max_cand_len: usize,
    has_reading_emb: bool,
    max_read_len: usize,
    mid_no_sep: bool,
    max_right_ctx: usize,
    has_path_head: bool,
    path_w_cost: f32,
    path_w_head: f32,
    path_w_err: f32,
    path_w_cand: f32,
    model: PathBuf,
}

impl fmt::Debug for SurfaceRefiner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurfaceRefiner")
            .field("model", &self.model)
            .field("vocab_type", &self.vocab_type)
            .field("gamma_cand", &self.gamma_cand)
            .field("max_ctx", &self.max_ctx)
            .field("k", &self.max_candidates)
            .field("cand_len", &self.max_cand_len)
            .field("has_reading_emb", &self.has_reading_emb)
            .field("mid_no_sep", &self.mid_no_sep)
            .field("max_right_ctx", &self.max_right_ctx)
            .field("has_path_head", &self.has_path_head)
            .finish()
    }
}

impl SurfaceRefiner {
    /// Loads `model/surface_refiner.onnx`, returning `None` when the asset is absent.
    pub fn load_or_none(
        model_path: impl AsRef<Path>,
        vocab: CharVocab,
        intra_threads: Option<usize>,
    ) -> Option<Self> {
        Self::load(model_path, vocab, intra_threads).ok().flatten()
    }

    /// Loads the refiner, failing when the asset is corrupt or the session cannot be created.
    ///
    /// When the ONNX metadata specifies `vocab_type = "subword"`, loads `unigram_vocab.tsv`
    /// from the same directory as `model_path` (returning `Err(AssetMissing)` if absent).
    /// `intra_threads` caps the ONNX Runtime intra-op thread pool; `None` uses the shared default.
    pub fn load(
        model_path: impl AsRef<Path>,
        vocab: CharVocab,
        intra_threads: Option<usize>,
    ) -> Result<Option<Self>> {
        let model = model_path.as_ref().to_path_buf();
        let unigram_path = model.with_file_name("unigram_vocab.tsv");
        Self::load_with_unigram(model, unigram_path, vocab, intra_threads)
    }

    /// Loads the refiner with an explicit `unigram_vocab.tsv` path for `vocab_type = "subword"`.
    pub fn load_with_unigram(
        model_path: impl AsRef<Path>,
        unigram_path: impl AsRef<Path>,
        char_vocab: CharVocab,
        intra_threads: Option<usize>,
    ) -> Result<Option<Self>> {
        let model = model_path.as_ref().to_path_buf();
        if !model.exists() {
            tracing::debug!(
                "surface refiner asset not present at {}; stage 2 disabled",
                model.display()
            );
            return Ok(None);
        }
        let env = environment().ok_or_else(|| {
            EngineError::OrtUnavailable("ONNX Runtime library could not be loaded".to_string())
        })?;
        let builder = Session::builder(env).map_err(|e| ort_error("Session::builder", e))?;
        let builder = builder
            .with_intra_threads(intra_threads.unwrap_or(DEFAULT_INTRA_THREADS).max(1))
            .map_err(|e| ort_error("with_intra_threads", e))?;
        let builder = builder
            .with_inter_threads(1)
            .map_err(|e| ort_error("with_inter_threads", e))?;
        let mut builder = builder
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| ort_error("with_optimization_level", e))?;
        let session = builder
            .commit_from_file(&model)
            .map_err(|e| ort_error("failed to open surface_refiner.onnx", e))?;

        let (
            gamma_cand,
            max_ctx,
            max_candidates,
            max_cand_len,
            vocab_type,
            cls_id,
            sep_id,
            pad_id,
            mask_id,
            unk_id,
            has_reading_emb,
            max_read_len,
            mid_no_sep,
            max_right_ctx,
            has_path_head,
            path_w_cost,
            path_w_head,
            path_w_err,
            path_w_cand,
        ) = {
            let metadata = session.metadata().ok();
            let meta_flag = |key: &str| -> bool {
                metadata
                    .as_ref()
                    .and_then(|m| m.custom(key))
                    .is_some_and(|v| v.trim() == "1")
            };
            let meta_str = |key: &str| -> Option<String> {
                metadata
                    .as_ref()
                    .and_then(|m| m.custom(key))
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            };
            let meta_f32 = |key: &str| -> Option<f32> {
                metadata
                    .as_ref()
                    .and_then(|m| m.custom(key))
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
            };
            let meta_usize = |key: &str| -> Option<usize> {
                metadata
                    .as_ref()
                    .and_then(|m| m.custom(key))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .filter(|v| *v > 0)
            };
            let meta_id = |key: &str| -> Option<i64> {
                metadata
                    .as_ref()
                    .and_then(|m| m.custom(key))
                    .and_then(|v| v.trim().parse::<i64>().ok())
                    .filter(|v| *v >= 0)
            };
            (
                meta_f32("gamma_cand").unwrap_or(DEFAULT_GAMMA_CAND),
                meta_usize("max_ctx").unwrap_or(DEFAULT_MAX_CTX),
                meta_usize("k").unwrap_or(DEFAULT_MAX_CANDIDATES),
                meta_usize("cand_len").unwrap_or(DEFAULT_MAX_CAND_LEN),
                meta_str("vocab_type").unwrap_or_else(|| VOCAB_TYPE_CHAR.to_string()),
                meta_id("cls_id"),
                meta_id("sep_id"),
                meta_id("pad_id"),
                meta_id("mask_id"),
                meta_id("unk_id"),
                meta_flag("has_reading_emb")
                    || (session.inputs().iter().any(|i| i.name() == "read_ids")
                        && session.inputs().iter().any(|i| i.name() == "read_mask")),
                meta_usize("max_read_len").unwrap_or(DEFAULT_MAX_READ_LEN),
                meta_flag("mid_no_sep"),
                meta_usize("max_right_ctx").unwrap_or(DEFAULT_MAX_RIGHT_CTX),
                meta_flag("has_path_head")
                    || session.outputs().iter().any(|o| o.name() == "path_logits"),
                meta_f32("path_w_cost").unwrap_or(DEFAULT_PATH_W_COST),
                meta_f32("path_w_head").unwrap_or(DEFAULT_PATH_W_HEAD),
                meta_f32("path_w_err").unwrap_or(DEFAULT_PATH_W_ERR),
                meta_f32("path_w_cand").unwrap_or(DEFAULT_PATH_W_CAND),
            )
        };

        let vocab = if vocab_type == VOCAB_TYPE_SUBWORD {
            let unigram_path = unigram_path.as_ref();
            if !unigram_path.exists() {
                return Err(EngineError::AssetMissing(unigram_path.to_path_buf()));
            }
            let unigram = UnigramVocab::open(unigram_path)?;
            RefinerVocab::Subword(unigram.with_special_tokens(
                cls_id.unwrap_or(unigram.cls()),
                sep_id.unwrap_or(unigram.sep()),
                pad_id.unwrap_or(unigram.pad()),
                mask_id.unwrap_or(unigram.mask()),
                unk_id.unwrap_or(unigram.unk()),
            ))
        } else {
            RefinerVocab::Char(char_vocab)
        };

        tracing::info!(
            "loaded surface refiner (vocab_type={vocab_type}, gamma_cand={gamma_cand}, max_ctx={max_ctx}, k={max_candidates}, cand_len={max_cand_len}, read_emb={has_reading_emb}, mid_no_sep={mid_no_sep}, max_right_ctx={max_right_ctx}, path_head={has_path_head})"
        );

        Ok(Some(SurfaceRefiner {
            session: Mutex::new(session),
            vocab,
            vocab_type,
            gamma_cand,
            max_ctx,
            max_candidates,
            max_cand_len,
            has_reading_emb,
            max_read_len: max_read_len.max(1),
            mid_no_sep,
            max_right_ctx,
            has_path_head,
            path_w_cost,
            path_w_head,
            path_w_err,
            path_w_cand,
            model,
        }))
    }

    /// Model file this refiner was created from.
    pub fn model_path(&self) -> &Path {
        &self.model
    }

    /// Vocabulary kind declared in ONNX metadata (`"char"` or `"subword"`).
    pub fn vocab_type(&self) -> &str {
        &self.vocab_type
    }

    /// Candidate-logit fusion weight.
    pub fn gamma_cand(&self) -> f32 {
        self.gamma_cand
    }

    /// Context limit fed to the model (characters for `char`, subword tokens for `subword`).
    pub fn max_ctx(&self) -> usize {
        self.max_ctx
    }

    /// Candidate slots per segment.
    pub fn max_candidates(&self) -> usize {
        self.max_candidates
    }

    /// Candidate length fed to the model (characters for `char`, subword tokens for `subword`).
    pub fn max_cand_len(&self) -> usize {
        self.max_cand_len
    }

    /// Whether the model takes per-segment reading embeddings (`read_ids` / `read_mask`).
    pub fn has_reading_emb(&self) -> bool {
        self.has_reading_emb
    }

    /// Reading length fed to the model (subword tokens).
    pub fn max_read_len(&self) -> usize {
        self.max_read_len
    }

    /// Whether mid-sentence contexts drop the `[SEP]` separators (Phase B).
    pub fn mid_no_sep(&self) -> bool {
        self.mid_no_sep
    }

    /// Right-context length fed to the model (subword tokens).
    pub fn max_right_ctx(&self) -> usize {
        self.max_right_ctx
    }

    /// Whether the model exposes the Phase C path head (`path_logits`).
    pub fn has_path_head(&self) -> bool {
        self.has_path_head
    }

    /// Phase C fusion weights `(w_cost, w_head, w_err, w_cand)`.
    pub fn path_weights(&self) -> (f32, f32, f32, f32) {
        (
            self.path_w_cost,
            self.path_w_head,
            self.path_w_err,
            self.path_w_cand,
        )
    }

    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs one `B = 1` forward pass over the chosen surface sentence.
    pub fn refine(
        &self,
        context: &str,
        surfaces: &[String],
        candidates: &[Vec<String>],
    ) -> Result<RefinerOutput> {
        if surfaces.is_empty() {
            return Ok(RefinerOutput::empty());
        }
        let request = RefinerPathRequest::new(surfaces.to_vec(), candidates.to_vec());
        Ok(self
            .refine_batch(context, "", &[request])?
            .into_iter()
            .next()
            .unwrap_or_else(RefinerOutput::empty))
    }

    /// Scores several candidate paths in a single forward pass (Phase C).
    ///
    /// Inputs and outputs are switched automatically on the model's metadata: reading embeddings
    /// (`read_ids` / `read_mask`), the mid-sentence `[SEP]` rule and the `path_logits` head are
    /// only fed/read when the loaded model declares them.
    pub fn refine_batch(
        &self,
        context: &str,
        right_context: &str,
        paths: &[RefinerPathRequest],
    ) -> Result<Vec<RefinerOutput>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if paths.iter().all(|path| path.surfaces.is_empty()) {
            return Ok(paths.iter().map(|_| RefinerOutput::empty()).collect());
        }

        let read_len = if self.has_reading_emb {
            self.max_read_len
        } else {
            0
        };
        let encoded: Vec<EncodedRefinerInput> = paths
            .iter()
            .map(|request| {
                encode_refiner_input_full(
                    &self.vocab,
                    context,
                    &request.surfaces,
                    &request.candidates,
                    self.max_ctx,
                    self.max_candidates,
                    self.max_cand_len,
                    RefinerInputOptions {
                        right_context,
                        max_right_ctx: self.max_right_ctx,
                        mid_no_sep: self.mid_no_sep,
                        span_readings: if self.has_reading_emb {
                            &request.span_readings
                        } else {
                            &[]
                        },
                        max_read_len: read_len,
                    },
                )
            })
            .collect();
        let batch = collate_refiner_batch(
            &encoded,
            self.max_candidates,
            self.max_cand_len,
            read_len,
            self.vocab.pad(),
        );

        let b = batch.batch_size as i64;
        let w = batch.max_spans as i64;
        let k = self.max_candidates;
        let seq_shape = vec![b, batch.max_seq_len as i64];
        let span_shape = vec![b, w];
        let cand_shape = vec![b, w, k as i64, self.max_cand_len as i64];

        let mut inputs: Vec<(&'static str, SessionInputValue<'static>)> = vec![
            (
                "input_ids",
                tensor_i64(seq_shape.clone(), batch.input_ids.clone())?.into(),
            ),
            (
                "attention_mask",
                tensor_i64(seq_shape, batch.attention_mask.clone())?.into(),
            ),
            ("starts", tensor_i64(span_shape.clone(), batch.starts.clone())?.into()),
            ("ends", tensor_i64(span_shape.clone(), batch.ends.clone())?.into()),
            (
                "cand_ids",
                tensor_i64(cand_shape.clone(), batch.cand_ids.clone())?.into(),
            ),
            (
                "cand_mask",
                tensor_i64(cand_shape, batch.cand_mask.clone())?.into(),
            ),
        ];
        if self.has_reading_emb {
            let read_shape = vec![b, w, batch.max_read_len as i64];
            inputs.push((
                "read_ids",
                tensor_i64(read_shape.clone(), batch.read_ids.clone())?.into(),
            ));
            inputs.push((
                "read_mask",
                tensor_i64(read_shape, batch.read_mask.clone())?.into(),
            ));
        }

        let mut selector = OutputSelector::no_default()
            .with("err_logits")
            .with("cand_logits");
        if self.has_path_head {
            selector = selector.with("path_logits");
        }
        let run_options = RunOptions::new()
            .map_err(|e| ort_error("RunOptions::new", e))?
            .with_outputs(selector);

        let (err_logits, cand_logits, path_logits) = {
            let mut session = self.lock();
            let outputs = session
                .run_with_options(inputs, &run_options)
                .map_err(|e| ort_error("surface refiner inference failed", e))?;
            let path_logits = if self.has_path_head {
                extract_f32(&outputs, "path_logits")?
            } else {
                Vec::new()
            };
            (
                extract_f32(&outputs, "err_logits")?,
                extract_f32(&outputs, "cand_logits")?,
                path_logits,
            )
        };

        Ok(paths
            .iter()
            .enumerate()
            .map(|(bi, _)| {
                let spans = encoded[bi].span_count;
                let err_row = batch_row(
                    &err_logits,
                    batch.batch_size * batch.max_spans,
                    bi,
                    batch.max_spans,
                    spans,
                );
                let cand_row = batch_row(
                    &cand_logits,
                    batch.batch_size * batch.max_spans * k,
                    bi,
                    batch.max_spans * k,
                    spans * k,
                );
                let err_probs: Vec<f32> = err_row.iter().map(|v| sigmoid(*v)).collect();
                let cand_rows: Vec<Vec<f32>> = (0..spans)
                    .map(|w| {
                        let base = w * k;
                        (0..k)
                            .map(|j| cand_row.get(base + j).copied().unwrap_or(0.0))
                            .collect()
                    })
                    .collect();
                let path_logit = path_logits.get(bi).copied().unwrap_or(0.0);
                RefinerOutput {
                    err_probs,
                    cand_logits: cand_rows,
                    path_logit,
                    err_logits: err_row,
                }
            })
            .collect())
    }
}

/// Copies the `row_len` values of batch row `row` out of a flat tensor.
///
/// When the model folds the batch axis away (`data.len() < batch_len`), only the first row holds
/// data and later rows stay zero-filled.
fn batch_row(
    data: &[f32],
    batch_len: usize,
    row: usize,
    row_stride: usize,
    row_len: usize,
) -> Vec<f32> {
    if data.len() >= batch_len {
        let base = row * row_stride;
        data.get(base..base + row_len)
            .map(<[f32]>::to_vec)
            .unwrap_or_else(|| vec![0.0; row_len])
    } else if row == 0 {
        let mut out = vec![0.0; row_len];
        let copy = row_len.min(data.len());
        out[..copy].copy_from_slice(&data[..copy]);
        out
    } else {
        vec![0.0; row_len]
    }
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

fn tensor_i64(shape: Vec<i64>, data: Vec<i64>) -> Result<Tensor<i64>> {
    Tensor::from_array((shape, data)).map_err(|e| ort_error("failed to build i64 tensor", e))
}

fn extract_f32(outputs: &ort::session::SessionOutputs<'_>, name: &str) -> Result<Vec<f32>> {
    let value = outputs
        .get(name)
        .ok_or_else(|| EngineError::Inference(format!("model did not return output `{name}`")))?;
    let (_, data) = value
        .try_extract_tensor::<f32>()
        .map_err(|e| ort_error(&format!("failed to extract `{name}`"), e))?;
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab() -> CharVocab {
        let text = "[PAD]\n[UNK]\n[CLS]\n[SEP]\nき\nょ\nう\nは\n今\n日\n";
        CharVocab::from_bytes(text.as_bytes(), PathBuf::from("<test>")).unwrap()
    }

    #[test]
    fn encodes_segment_boundaries() {
        let v = vocab();
        let surfaces = vec!["今日".to_string(), String::new(), "は".to_string()];
        let cands = vec![
            vec!["今日".to_string(), "京".to_string()],
            vec![],
            vec!["は".to_string()],
        ];
        let enc = encode_refiner_input(&v, "あ", &surfaces, &cands, 8, 4, 6);
        // 1 (CLS) + 1 (ctx) + 1 (SEP) + 2 (今日) + 1 (UNK) + 1 (は) + 1 (SEP)
        assert_eq!(enc.seq_len, 8);
        assert_eq!(enc.starts, vec![3, 5, 6]);
        assert_eq!(enc.ends, vec![5, 6, 7]);
        assert!(enc.starts[0] >= 1);
        assert!(enc.ends.iter().all(|e| *e < enc.seq_len as i64));
        assert_eq!(enc.cand_ids.len(), 3 * 4 * 6);
        assert_eq!(enc.cand_ids[0], 8); // 今
        assert_eq!(enc.cand_ids[1], 9); // 日
        assert_eq!(enc.cand_mask[0], 1);
        assert_eq!(enc.cand_mask[2], 0);
        // Span 0 candidate 1 is "京", which is not in the vocabulary.
        assert_eq!(enc.cand_ids[6], v.unk());
        assert_eq!(enc.cand_mask[6], 1);
        assert_eq!(enc.cand_ids[7], v.pad());
        assert_eq!(enc.cand_mask[7], 0);
    }

    #[test]
    fn respects_max_ctx_and_max_cand_len() {
        let v = vocab();
        let surfaces = vec!["きょう".to_string()];
        let cands = vec![vec!["きょうはきょうは".to_string()]];
        let enc = encode_refiner_input(&v, "あああ", &surfaces, &cands, 1, 2, 2);
        // ctx truncated to 1 char → 1 (CLS) + 1 (ctx) + 1 (SEP) + 3 (きょう) + 1 (SEP)
        assert_eq!(enc.seq_len, 7);
        assert_eq!(enc.cand_ids.len(), 2 * 2);
        assert_eq!(enc.cand_ids[0], 4);
        assert_eq!(enc.cand_ids[1], 5);
        assert_eq!(enc.cand_ids[2], v.pad());
    }

    #[test]
    fn subword_vocab_encodes_token_spans_and_context_limit() {
        let tsv = "\
<unk>\t0
<s>\t0
</s>\t0
<pad>\t0
[SEP]\t0
<mask>\t0
今日\t-1.0
は\t-2.0
あ\t-3.0
京\t-2.5
";
        let uv = UnigramVocab::from_bytes(tsv.as_bytes(), PathBuf::from("<test>")).unwrap();
        let rv = RefinerVocab::Subword(uv.clone());
        let surfaces = vec!["今日".to_string(), String::new(), "は".to_string()];
        let cands = vec![
            vec!["今日".to_string(), "京".to_string()],
            vec![],
            vec!["は".to_string()],
        ];
        // "あああ" = 3 tokens, truncated to max_ctx = 2 tokens.
        let enc = encode_refiner_input_with_vocab(&rv, "あああ", &surfaces, &cands, 2, 2, 4);
        // 1 (<s>) + 2 (ああ) + 1 (</s>) + 1 (今日) + 1 (<unk>) + 1 (は) + 1 (</s>) = 8
        assert_eq!(enc.seq_len, 8);
        assert_eq!(enc.input_ids, vec![1, 8, 8, 2, 6, 0, 7, 2]);
        assert_eq!(enc.starts, vec![4, 5, 6]);
        assert_eq!(enc.ends, vec![5, 6, 7]);
        assert_eq!(enc.cand_ids[0], 6); // 今日
        assert_eq!(enc.cand_mask[0], 1);
        assert_eq!(enc.cand_ids[1], uv.pad());
        assert_eq!(enc.cand_ids[4], 9); // 京
    }

    #[test]
    fn right_context_and_sep_rules_follow_the_training_recipe() {
        let v = vocab();
        let surfaces = vec!["今日".to_string()];
        let cands = vec![vec!["今日".to_string()]];

        // mid_no_sep = false: `[CLS] ctx [SEP] spans [SEP] right [SEP]`.
        let enc = encode_refiner_input_full(
            &RefinerVocab::Char(v.clone()),
            "は",
            &surfaces,
            &cands,
            8,
            2,
            4,
            RefinerInputOptions {
                right_context: "きょう",
                max_right_ctx: 4,
                ..RefinerInputOptions::default()
            },
        );
        // CLS は SEP 今 日 SEP き ょ う SEP
        assert_eq!(enc.input_ids, vec![2, 7, 3, 8, 9, 3, 4, 5, 6, 3]);
        assert_eq!(enc.starts, vec![3]);
        assert_eq!(enc.ends, vec![5]);

        // mid_no_sep = true drops the separators inside a sentence.
        let enc = encode_refiner_input_full(
            &RefinerVocab::Char(v.clone()),
            "は",
            &surfaces,
            &cands,
            8,
            2,
            4,
            RefinerInputOptions {
                right_context: "きょう",
                max_right_ctx: 4,
                mid_no_sep: true,
                ..RefinerInputOptions::default()
            },
        );
        // CLS は 今 日 き ょ う SEP
        assert_eq!(enc.input_ids, vec![2, 7, 8, 9, 4, 5, 6, 3]);

        // A context that ends the sentence keeps its separator even with mid_no_sep.
        let enc = encode_refiner_input_full(
            &RefinerVocab::Char(v.clone()),
            "は。",
            &surfaces,
            &cands,
            8,
            2,
            4,
            RefinerInputOptions {
                mid_no_sep: true,
                ..RefinerInputOptions::default()
            },
        );
        assert_eq!(enc.input_ids[3], 3, "sentence end restores the [SEP]");
    }

    #[test]
    fn reading_embeddings_fill_read_ids_and_mask() {
        let v = vocab();
        let surfaces = vec!["今日".to_string(), "は".to_string()];
        let cands = vec![vec!["今日".to_string()], vec!["は".to_string()]];
        let readings = vec!["きょう".to_string(), String::new()];
        let enc = encode_refiner_input_full(
            &RefinerVocab::Char(v),
            "",
            &surfaces,
            &cands,
            8,
            2,
            4,
            RefinerInputOptions {
                span_readings: &readings,
                max_read_len: 2,
                ..RefinerInputOptions::default()
            },
        );
        assert_eq!(enc.max_read_len, 2);
        assert_eq!(enc.read_ids.len(), 2 * 2);
        // "きょう" is cut to its first two tokens.
        assert_eq!(&enc.read_ids[..2], &[4, 5]);
        assert_eq!(&enc.read_mask[..2], &[1, 1]);
        // The empty reading stays fully masked out.
        assert_eq!(&enc.read_ids[2..], &[0, 0]);
        assert_eq!(&enc.read_mask[2..], &[0, 0]);
    }

    #[test]
    fn collating_pads_paths_to_a_common_batch_shape() {
        let v = RefinerVocab::Char(vocab());
        let short = encode_refiner_input_full(
            &v,
            "",
            &["は".to_string()],
            &[vec!["は".to_string()]],
            8,
            2,
            4,
            RefinerInputOptions::default(),
        );
        let long = encode_refiner_input_full(
            &v,
            "",
            &["今日".to_string(), "は".to_string()],
            &[vec!["今日".to_string()], vec!["は".to_string()]],
            8,
            2,
            4,
            RefinerInputOptions::default(),
        );
        let batch = collate_refiner_batch(&[short.clone(), long.clone()], 2, 4, 0, v.pad());
        assert_eq!(batch.batch_size, 2);
        assert_eq!(batch.max_seq_len, long.seq_len);
        assert_eq!(batch.max_spans, 2);
        assert_eq!(batch.input_ids.len(), 2 * long.seq_len);
        // Row 0 keeps its own length and is padded afterwards.
        assert_eq!(batch.input_ids[0..short.seq_len], short.input_ids[..]);
        assert!(batch.input_ids[short.seq_len..long.seq_len]
            .iter()
            .all(|id| *id == v.pad()));
        // Span ids are written with the shared span stride.
        assert_eq!(batch.starts[0], short.starts[0]);
        assert_eq!(batch.starts[2], long.starts[0]);
        assert_eq!(batch.starts[3], long.starts[1]);
        assert_eq!(batch.ends[3], long.ends[1]);
    }

    #[test]
    fn batch_row_tolerates_a_folded_batch_axis() {
        // Two rows of two values.
        let data = vec![1.0, 2.0, 3.0, 4.0];
        assert_eq!(batch_row(&data, 4, 1, 2, 2), vec![3.0, 4.0]);
        // Folded: the model returned only the first row.
        assert_eq!(batch_row(&[5.0, 6.0], 4, 0, 2, 2), vec![5.0, 6.0]);
        assert_eq!(batch_row(&[5.0, 6.0], 4, 1, 2, 2), vec![0.0, 0.0]);
    }

    #[test]
    fn sigmoid_is_stable() {
        assert!((sigmoid(0.0) - 0.5).abs() < 1e-6);
        assert!(sigmoid(50.0) > 0.99);
        assert!(sigmoid(-50.0) < 0.01);
    }
}
