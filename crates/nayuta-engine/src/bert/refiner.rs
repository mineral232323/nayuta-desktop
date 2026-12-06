//! Stage-2 non-autoregressive surface refiner (`model/surface_refiner.onnx`, optional).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ort::session::builder::GraphOptimizationLevel;
use ort::session::{OutputSelector, RunOptions, Session};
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

/// Encoded `B = 1` refiner input.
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
}

/// Refiner output: `p_err(w)` and per-candidate logits.
#[derive(Clone, Debug)]
pub struct RefinerOutput {
    pub err_probs: Vec<f32>,
    pub cand_logits: Vec<Vec<f32>>,
}

impl RefinerOutput {
    pub fn empty() -> Self {
        RefinerOutput {
            err_probs: Vec::new(),
            cand_logits: Vec::new(),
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
    )
}

fn encode_refiner_input_impl<V: RefinerVocabLike + ?Sized>(
    vocab: &V,
    context: &str,
    surfaces: &[String],
    candidates: &[Vec<String>],
    max_ctx: usize,
    max_candidates: usize,
    max_cand_len: usize,
) -> EncodedRefinerInput {
    let mut seq: Vec<i64> = Vec::with_capacity(16);
    seq.push(vocab.cls());
    if !context.is_empty() {
        seq.extend(vocab.encode_ctx(context, max_ctx));
    }
    seq.push(vocab.sep());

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

        let (gamma_cand, max_ctx, max_candidates, max_cand_len, vocab_type, cls_id, sep_id, pad_id, mask_id, unk_id) = {
            let metadata = session.metadata().ok();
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
            "loaded surface refiner (vocab_type={vocab_type}, gamma_cand={gamma_cand}, max_ctx={max_ctx}, k={max_candidates}, cand_len={max_cand_len})"
        );

        Ok(Some(SurfaceRefiner {
            session: Mutex::new(session),
            vocab,
            vocab_type,
            gamma_cand,
            max_ctx,
            max_candidates,
            max_cand_len,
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
        let enc = encode_refiner_input_with_vocab(
            &self.vocab,
            context,
            surfaces,
            candidates,
            self.max_ctx,
            self.max_candidates,
            self.max_cand_len,
        );
        let w = enc.span_count;
        let cand_shape = vec![
            1,
            w as i64,
            self.max_candidates as i64,
            self.max_cand_len as i64,
        ];
        let run_options = RunOptions::new()
            .map_err(|e| ort_error("RunOptions::new", e))?
            .with_outputs(
                OutputSelector::no_default()
                    .with("err_logits")
                    .with("cand_logits"),
            );

        let (err_logits, cand_logits) = {
            let mut session = self.lock();
            let outputs = session
                .run_with_options(
                    ort::inputs![
                        "input_ids" => tensor_i64(vec![1, enc.seq_len as i64], enc.input_ids)?,
                        "attention_mask" => tensor_i64(vec![1, enc.seq_len as i64], enc.attention_mask)?,
                        "starts" => tensor_i64(vec![1, w as i64], enc.starts)?,
                        "ends" => tensor_i64(vec![1, w as i64], enc.ends)?,
                        "cand_ids" => tensor_i64(cand_shape.clone(), enc.cand_ids)?,
                        "cand_mask" => tensor_i64(cand_shape, enc.cand_mask)?,
                    ],
                    &run_options,
                )
                .map_err(|e| ort_error("surface refiner inference failed", e))?;
            (
                extract_f32(&outputs, "err_logits")?,
                extract_f32(&outputs, "cand_logits")?,
            )
        };

        let err_probs: Vec<f32> = (0..w)
            .map(|i| sigmoid(err_logits.get(i).copied().unwrap_or(0.0)))
            .collect();
        let k = self.max_candidates;
        let cand_rows: Vec<Vec<f32>> = (0..w)
            .map(|i| {
                let base = i * k;
                (0..k)
                    .map(|j| cand_logits.get(base + j).copied().unwrap_or(0.0))
                    .collect()
            })
            .collect();

        Ok(RefinerOutput {
            err_probs,
            cand_logits: cand_rows,
        })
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
    fn sigmoid_is_stable() {
        assert!((sigmoid(0.0) - 0.5).abs() < 1e-6);
        assert!(sigmoid(50.0) > 0.99);
        assert!(sigmoid(-50.0) < 0.01);
    }
}
