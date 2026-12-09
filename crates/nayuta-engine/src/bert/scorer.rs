//! Stage-1 character-level BERT scorer (`model/scorer.onnx`).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ort::session::builder::GraphOptimizationLevel;
use ort::session::{OutputSelector, RunOptions, Session, SessionInputValue};
use ort::value::Tensor;

use crate::bert::{environment, ort_error, DEFAULT_INTRA_THREADS};
use crate::error::{EngineError, Result};
use crate::vocab::CharVocab;

/// Maximum context characters fed to the model.
pub const MAX_CTX: usize = 64;
/// Maximum reading characters fed to the model.
pub const MAX_READ: usize = 48;
/// Maximum surface length per candidate.
pub const MAX_SURF: usize = 12;
/// Number of candidate slots per span.
pub const MAX_CANDIDATES: usize = 8;

/// One span to score.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanRequest {
    pub start: usize,
    pub end: usize,
    pub surfaces: Vec<String>,
}

impl SpanRequest {
    pub fn new(start: usize, end: usize, surfaces: Vec<String>) -> Self {
        SpanRequest {
            start,
            end,
            surfaces,
        }
    }
}

/// Materials for one online-learning update.
#[derive(Clone, Debug)]
pub struct PhiResult {
    pub logits: Vec<f32>,
    pub extra: Vec<f32>,
    pub phi: Vec<Vec<f32>>,
}

/// Thin wrapper around the ONNX scorer session.
pub struct BertScorer {
    session: Mutex<Session>,
    vocab: CharVocab,
    hidden: usize,
    has_w: bool,
    has_extra: bool,
    has_phi: bool,
    model: PathBuf,
}

impl fmt::Debug for BertScorer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BertScorer")
            .field("model", &self.model)
            .field("hidden", &self.hidden)
            .field("supports_online_learning", &self.supports_online_learning())
            .finish()
    }
}

impl BertScorer {
    /// Creates a session for `model/scorer.onnx`, using `vocab` for tokenization.
    ///
    /// `intra_threads` caps the ONNX Runtime intra-op thread pool (two per-model threads keep the
    /// daemon responsive on desktop while still using both P-cores); `None` uses the same default.
    pub fn load(
        model_path: impl AsRef<Path>,
        vocab: CharVocab,
        intra_threads: Option<usize>,
    ) -> Result<Self> {
        let model = model_path.as_ref().to_path_buf();
        if !model.exists() {
            return Err(EngineError::AssetMissing(model));
        }
        let env = environment().ok_or_else(|| {
            EngineError::OrtUnavailable("ONNX Runtime library could not be loaded".to_string())
        })?;
        let builder = Session::builder(env).map_err(|e| ort_error("Session::builder", e))?;
        let builder = builder
            .with_intra_threads(intra_threads.unwrap_or(DEFAULT_INTRA_THREADS).max(1))
            .map_err(|e| ort_error("with_intra_threads", e))?;
        let mut builder = builder
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| ort_error("with_optimization_level", e))?;
        let session = builder
            .commit_from_file(&model)
            .map_err(|e| ort_error("failed to open scorer.onnx", e))?;

        let w_input = session.inputs().iter().find(|input| input.name() == "w");
        let has_w = w_input.is_some();
        let has_extra = session.outputs().iter().any(|output| output.name() == "extra");
        let has_phi = session.outputs().iter().any(|output| output.name() == "phi");
        let hidden = w_input
            .and_then(|input| match input.dtype() {
                ort::value::ValueType::Tensor { shape, .. } => shape.get(1).copied(),
                _ => None,
            })
            .filter(|hidden| *hidden > 0)
            .map(|hidden| hidden as usize)
            .unwrap_or(384);

        Ok(BertScorer {
            session: Mutex::new(session),
            vocab,
            hidden,
            has_w,
            has_extra,
            has_phi,
            model,
        })
    }

    /// Whether this `scorer.onnx` exposes the online-learning `w`/`extra`/`phi` tensors.
    pub fn supports_online_learning(&self) -> bool {
        self.has_w && self.has_extra && self.has_phi
    }

    /// Generation identifier of the loaded `scorer.onnx` (`scorer-<size>`).
    ///
    /// Online-learning weights are tied to the scorer's embedding space, so this signature lets
    /// the learner drop weights learned against a previous model (Android's
    /// `BertScorer.modelSignature`).
    pub fn model_signature(&self) -> String {
        let size = std::fs::metadata(&self.model)
            .map(|meta| meta.len())
            .unwrap_or_default();
        format!("scorer-{size}")
    }

    /// Dimension of the online-learning weight vector.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// Tokenizer used by this model.
    pub fn vocab(&self) -> &CharVocab {
        &self.vocab
    }

    /// Model file this scorer was created from.
    pub fn model_path(&self) -> &Path {
        &self.model
    }

    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Scores every span, returning `(logits + extra)` in `[spans][K]` shape.
    ///
    /// Slots beyond a span's surface count are `-1e4`, exactly like the reference.
    pub fn score(
        &self,
        context: &str,
        reading: &str,
        spans: &[SpanRequest],
        k: usize,
        w: &[f32],
    ) -> Result<Vec<Vec<f32>>> {
        if spans.is_empty() {
            return Ok(Vec::new());
        }
        let enc = encode_inputs(&self.vocab, self.hidden, context, reading, spans, k, w);
        let span_in_window = enc.span_in_window.clone();
        let inputs = build_session_inputs(enc, self.hidden, k, self.has_w)?;
        let mut selector = OutputSelector::no_default().with("logits");
        if self.has_extra {
            selector = selector.with("extra");
        }
        let run_options = RunOptions::new()
            .map_err(|e| ort_error("RunOptions::new", e))?
            .with_outputs(selector);

        let (logits, extra) = {
            let mut session = self.lock();
            let outputs = session
                .run_with_options(inputs, &run_options)
                .map_err(|e| ort_error("scorer inference failed", e))?;
            let logits = extract_f32(&outputs, "logits")?;
            let extra = if self.has_extra {
                extract_f32(&outputs, "extra")?
            } else {
                Vec::new()
            };
            (logits, extra)
        };

        let mut out = vec![vec![-1e4_f32; k]; spans.len()];
        for (i, span) in spans.iter().enumerate() {
            // Spans outside the truncated reading window are never scored; their row stays at
            // -1e4 so `log_softmax`/`rerank_scored` fall back to `WORST_LOGPROB`.
            if !span_in_window.get(i).copied().unwrap_or(false) {
                continue;
            }
            let n = span.surfaces.len().min(k);
            for (j, slot) in out[i].iter_mut().take(n).enumerate() {
                let idx = i * k + j;
                let raw = logits.get(idx).copied().unwrap_or(0.0);
                let extra = extra.get(idx).copied().unwrap_or(0.0);
                *slot = raw + extra;
            }
        }
        Ok(out)
    }

    /// Runs one `W = 1` forward pass and returns logits/extra/phi for `span`.
    pub fn phi_for_span(
        &self,
        context: &str,
        reading: &str,
        span: &SpanRequest,
        k: usize,
        w: &[f32],
    ) -> Result<Option<PhiResult>> {
        if !self.supports_online_learning() {
            return Ok(None);
        }
        let n = span.surfaces.len();
        if n == 0 {
            return Ok(None);
        }
        let spans = std::slice::from_ref(span);
        let enc = encode_inputs(&self.vocab, self.hidden, context, reading, spans, k, w);
        if !enc.span_in_window.first().copied().unwrap_or(false) {
            // The span lies outside the (truncated) reading window: nothing to learn from.
            return Ok(None);
        }
        let inputs = build_session_inputs(enc, self.hidden, k, true)?;
        let run_options = RunOptions::new()
            .map_err(|e| ort_error("RunOptions::new", e))?
            .with_outputs(
                OutputSelector::no_default()
                    .with("logits")
                    .with("extra")
                    .with("phi"),
            );

        let (logits, extra, phi) = {
            let mut session = self.lock();
            let outputs = session
                .run_with_options(inputs, &run_options)
                .map_err(|e| ort_error("scorer phi inference failed", e))?;
            (
                extract_f32(&outputs, "logits")?,
                extract_f32(&outputs, "extra")?,
                extract_f32(&outputs, "phi")?,
            )
        };

        let hidden = self.hidden;
        Ok(Some(PhiResult {
            logits: logits.iter().copied().take(n).collect(),
            extra: extra.iter().copied().take(n).collect(),
            phi: (0..n)
                .map(|c| {
                    phi.get(c * hidden..(c + 1) * hidden)
                        .map(<[f32]>::to_vec)
                        .unwrap_or_else(|| vec![0.0; hidden])
                })
                .collect(),
        }))
    }
}

struct EncodedInputs {
    input_ids: Vec<i64>,
    attention_mask: Vec<i64>,
    starts: Vec<i64>,
    ends: Vec<i64>,
    cand_ids: Vec<i64>,
    cand_mask: Vec<i64>,
    w: Vec<f32>,
    seq_len: usize,
    span_count: usize,
    /// Per-span flag: `false` when the span falls outside the truncated reading window.
    span_in_window: Vec<bool>,
}

fn encode_inputs(
    vocab: &CharVocab,
    hidden: usize,
    context: &str,
    reading: &str,
    spans: &[SpanRequest],
    k: usize,
    w: &[f32],
) -> EncodedInputs {
    let ctx = super::tail_chars(context, MAX_CTX);
    let read = super::head_chars(reading, MAX_READ);
    let ctx_ids = vocab.encode(&ctx);
    let mut read_ids = vocab.encode(&read);
    // A span can only exist inside a reading; guarantee one unit so the out-of-window fallback
    // window below always satisfies `1 <= start < end <= seq_len - 1`.
    if read_ids.is_empty() && !spans.is_empty() {
        read_ids.push(vocab.unk());
    }

    let seq_len = 1 + ctx_ids.len() + 1 + read_ids.len() + 1;
    let mut input_ids = Vec::with_capacity(seq_len);
    input_ids.push(vocab.cls());
    input_ids.extend_from_slice(&ctx_ids);
    input_ids.push(vocab.sep());
    input_ids.extend_from_slice(&read_ids);
    input_ids.push(vocab.sep());

    let offset = 1 + ctx_ids.len() + 1;
    let read_len = read_ids.len();
    let span_count = spans.len();
    let mut starts = vec![0i64; span_count];
    let mut ends = vec![0i64; span_count];
    let mut cand_ids = vec![0i64; span_count * k * MAX_SURF];
    let mut cand_mask = vec![0i64; span_count * k * MAX_SURF];
    let mut span_in_window = vec![false; span_count];
    for (i, span) in spans.iter().enumerate() {
        let in_window = span.start < span.end && span.start < read_len && span.end <= read_len;
        span_in_window[i] = in_window;
        if in_window {
            starts[i] = (offset + span.start) as i64;
            ends[i] = (offset + span.end) as i64;
        } else {
            // Positions past `MAX_READ` never reach ONNX: use a degenerate in-bounds window and
            // leave the candidate slots padded (mask 0), so the tensors stay structurally valid.
            starts[i] = offset as i64;
            ends[i] = (offset + 1) as i64;
            continue;
        }
        for (j, surface) in span.surfaces.iter().take(k).enumerate() {
            let ids = vocab.encode(surface);
            let n = ids.len().min(MAX_SURF);
            let base = (i * k + j) * MAX_SURF;
            for (t, id) in ids.iter().take(n).enumerate() {
                cand_ids[base + t] = *id;
                cand_mask[base + t] = 1;
            }
        }
    }

    let mut w_buf = vec![0.0_f32; hidden];
    for (dst, src) in w_buf.iter_mut().zip(w.iter()) {
        *dst = *src;
    }

    EncodedInputs {
        attention_mask: vec![1i64; seq_len],
        input_ids,
        starts,
        ends,
        cand_ids,
        cand_mask,
        w: w_buf,
        seq_len,
        span_count,
        span_in_window,
    }
}

fn build_session_inputs(
    enc: EncodedInputs,
    hidden: usize,
    k: usize,
    include_w: bool,
) -> Result<Vec<(&'static str, SessionInputValue<'static>)>> {
    let mut inputs: Vec<(&'static str, SessionInputValue<'static>)> = vec![
        (
            "input_ids",
            tensor_i64(vec![1, enc.seq_len as i64], enc.input_ids)?.into(),
        ),
        (
            "attention_mask",
            tensor_i64(vec![1, enc.seq_len as i64], enc.attention_mask)?.into(),
        ),
        (
            "starts",
            tensor_i64(vec![1, enc.span_count as i64], enc.starts)?.into(),
        ),
        (
            "ends",
            tensor_i64(vec![1, enc.span_count as i64], enc.ends)?.into(),
        ),
        (
            "cand_ids",
            tensor_i64(
                vec![1, enc.span_count as i64, k as i64, MAX_SURF as i64],
                enc.cand_ids,
            )?
            .into(),
        ),
        (
            "cand_mask",
            tensor_i64(
                vec![1, enc.span_count as i64, k as i64, MAX_SURF as i64],
                enc.cand_mask,
            )?
            .into(),
        ),
    ];
    if include_w {
        inputs.push((
            "w",
            tensor_f32(vec![1, hidden as i64], enc.w)?.into(),
        ));
    }
    Ok(inputs)
}

fn tensor_i64(shape: Vec<i64>, data: Vec<i64>) -> Result<Tensor<i64>> {
    Tensor::from_array((shape, data)).map_err(|e| ort_error("failed to build i64 tensor", e))
}

fn tensor_f32(shape: Vec<i64>, data: Vec<f32>) -> Result<Tensor<f32>> {
    Tensor::from_array((shape, data)).map_err(|e| ort_error("failed to build f32 tensor", e))
}

fn extract_f32(outputs: &ort::session::SessionOutputs<'_>, name: &str) -> Result<Vec<f32>> {
    let value = outputs.get(name).ok_or_else(|| {
        EngineError::Inference(format!("model did not return output `{name}`"))
    })?;
    let (_, data) = value
        .try_extract_tensor::<f32>()
        .map_err(|e| ort_error(&format!("failed to extract `{name}`"), e))?;
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab() -> CharVocab {
        let text = "[PAD]\n[UNK]\n[CLS]\n[SEP]\nき\nょ\nう\nは\n";
        CharVocab::from_bytes(text.as_bytes(), PathBuf::from("<test>")).unwrap()
    }

    /// Every span handed to ONNX must satisfy `1 <= starts[i] < ends[i] <= seq_len - 1`.
    fn assert_span_bounds(enc: &EncodedInputs) {
        for i in 0..enc.span_count {
            let start = enc.starts[i];
            let end = enc.ends[i];
            assert!(start >= 1, "span {i}: start {start} < 1");
            assert!(start < end, "span {i}: start {start} >= end {end}");
            assert!(
                end < enc.seq_len as i64,
                "span {i}: end {end} > seq_len - 1 ({})",
                enc.seq_len - 1
            );
        }
    }

    #[test]
    fn encodes_sequence_layout() {
        let vocab = vocab();
        let spans = vec![SpanRequest::new(
            0,
            2,
            vec!["今日".to_string(), "京".to_string()],
        )];
        let enc = encode_inputs(&vocab, 4, "あ", "きょう", &spans, MAX_CANDIDATES, &[0.5, 0.0]);
        // [CLS] + "あ" + [SEP] + "きょう" + [SEP]
        assert_eq!(enc.seq_len, 1 + 1 + 1 + 3 + 1);
        assert_eq!(enc.input_ids[0], vocab.cls());
        assert_eq!(enc.input_ids[1], vocab.unk());
        assert_eq!(enc.input_ids[2], vocab.sep());
        assert_eq!(enc.input_ids[3], 4); // き
        assert_eq!(*enc.input_ids.last().unwrap(), vocab.sep());
        assert_eq!(enc.attention_mask.len(), enc.seq_len);
        assert!(enc.attention_mask.iter().all(|m| *m == 1));
        // offset = 1 + ctx(1) + 1 = 3
        assert_eq!(enc.starts, vec![3]);
        assert_eq!(enc.ends, vec![5]);
        assert_eq!(enc.w.len(), 4);
        assert_eq!(enc.w[0], 0.5);
        // Candidate 0 = 今日 (today), truncated to MAX_SURF; mask marks the real characters.
        assert_eq!(enc.cand_ids.len(), MAX_CANDIDATES * MAX_SURF);
        assert_eq!(enc.cand_ids[0], vocab.unk());
        assert_eq!(enc.cand_mask[0], 1);
        assert_eq!(enc.cand_mask[1], 1);
        assert_eq!(enc.cand_ids[MAX_SURF], vocab.unk());
    }

    #[test]
    fn w_is_zero_padded_when_short() {
        let vocab = vocab();
        let spans = vec![SpanRequest::new(0, 1, vec!["き".to_string()])];
        let enc = encode_inputs(&vocab, 8, "", "き", &spans, 2, &[1.0]);
        assert_eq!(enc.w.len(), 8);
        assert_eq!(enc.w[0], 1.0);
        assert_eq!(enc.w[7], 0.0);
    }

    #[test]
    fn readings_longer_than_max_read_stay_in_bounds() {
        let vocab = vocab();
        // 60 characters, truncated to MAX_READ (48) tokens in the model input.
        let reading = "き".repeat(60);
        let spans = vec![
            SpanRequest::new(0, 3, vec!["今日".to_string()]),
            SpanRequest::new(45, 48, vec!["今日".to_string()]),
            // Ends exactly at the model window: still scorable.
            SpanRequest::new(46, 48, vec!["今日".to_string()]),
            // Starts at the window edge: out of window.
            SpanRequest::new(48, 50, vec!["今日".to_string()]),
            // Far outside the window.
            SpanRequest::new(58, 60, vec!["今日".to_string()]),
        ];
        let enc = encode_inputs(&vocab, 4, "", &reading, &spans, MAX_CANDIDATES, &[]);
        assert_eq!(enc.seq_len, 1 + 1 + 48 + 1);
        assert_eq!(
            enc.span_in_window,
            vec![true, true, true, false, false],
            "spans past MAX_READ must be flagged"
        );
        assert_span_bounds(&enc);

        // Out-of-window spans carry no candidate tokens at all (mask 0, pad ids).
        for &span_index in &[3usize, 4] {
            let base = span_index * MAX_CANDIDATES * MAX_SURF;
            let row = &enc.cand_mask[base..base + MAX_CANDIDATES * MAX_SURF];
            assert!(row.iter().all(|m| *m == 0), "span {span_index} scored anyway");
        }
        // In-window spans do carry candidates.
        assert_eq!(enc.cand_mask[0], 1);
    }

    #[test]
    fn every_span_is_in_bounds_for_empty_readings() {
        let vocab = vocab();
        let spans = vec![
            SpanRequest::new(0, 1, vec!["き".to_string()]),
            SpanRequest::new(0, 0, vec!["き".to_string()]),
        ];
        let enc = encode_inputs(&vocab, 2, "", "", &spans, 2, &[]);
        // The reading is padded with one [UNK] so a valid window always exists.
        assert_eq!(enc.seq_len, 1 + 1 + 1 + 1);
        assert_span_bounds(&enc);
        assert_eq!(enc.span_in_window, vec![true, false], "empty spans are invalid");
    }
}
