//! Stage-2 non-autoregressive surface refiner (`model/surface_refiner.onnx`, optional).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ort::session::builder::GraphOptimizationLevel;
use ort::session::{OutputSelector, RunOptions, Session};
use ort::value::Tensor;

use crate::bert::{environment, ort_error, DEFAULT_INTRA_THREADS};
use crate::error::{EngineError, Result};
use crate::vocab::CharVocab;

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

/// Builds the sentence-level refiner input.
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
    let mut seq: Vec<i64> = Vec::with_capacity(16);
    seq.push(vocab.cls());
    if !context.is_empty() {
        let ctx = super::tail_chars(context, max_ctx);
        seq.extend(vocab.encode(&ctx));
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
    vocab: CharVocab,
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

    /// Loads the refiner, failing when the asset is missing or the session cannot be created.
    ///
    /// `intra_threads` caps the ONNX Runtime intra-op thread pool; `None` uses the shared default.
    pub fn load(
        model_path: impl AsRef<Path>,
        vocab: CharVocab,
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

        let (gamma_cand, max_ctx, max_candidates, max_cand_len) = {
            let metadata = session.metadata().ok();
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
            (
                meta_f32("gamma_cand").unwrap_or(DEFAULT_GAMMA_CAND),
                meta_usize("max_ctx").unwrap_or(DEFAULT_MAX_CTX),
                meta_usize("k").unwrap_or(DEFAULT_MAX_CANDIDATES),
                meta_usize("cand_len").unwrap_or(DEFAULT_MAX_CAND_LEN),
            )
        };
        tracing::info!(
            "loaded surface refiner (gamma_cand={gamma_cand}, max_ctx={max_ctx}, k={max_candidates}, cand_len={max_cand_len})"
        );

        Ok(Some(SurfaceRefiner {
            session: Mutex::new(session),
            vocab,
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

    /// Candidate-logit fusion weight.
    pub fn gamma_cand(&self) -> f32 {
        self.gamma_cand
    }

    /// Context characters fed to the model.
    pub fn max_ctx(&self) -> usize {
        self.max_ctx
    }

    /// Candidate slots per segment.
    pub fn max_candidates(&self) -> usize {
        self.max_candidates
    }

    /// Candidate length fed to the model.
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
        let enc = encode_refiner_input(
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
    fn sigmoid_is_stable() {
        assert!((sigmoid(0.0) - 0.5).abs() < 1e-6);
        assert!(sigmoid(50.0) > 0.99);
        assert!(sigmoid(-50.0) < 0.01);
    }
}
