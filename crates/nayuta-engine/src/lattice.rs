//! Pure lattice / beam / rerank logic, mirroring `Lattice.kt` of Nayuta v0.2.17.
//!
//! Everything in this module is free of I/O and ONNX so it can be unit-tested on its own.
//! Constants are the Android `device` preset, so results match the reference implementation
//! byte for byte (given the same assets).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use crate::dictionary::Dictionary;

// ---------------------------------------------------------------------------
// Constants (Android v0.2.17 `device` preset)
// ---------------------------------------------------------------------------

/// Beam width for the bigram-guided search.
pub const BEAM: usize = 32;
/// Number of hypotheses kept after the search.
pub const WANT: usize = 48;
/// Upper bound on a span length in characters.
pub const MAX_SPAN_LEN: usize = 24;
/// Number of dictionary candidates per span.
pub const MAX_CANDIDATES: usize = 8;

/// Candidate paths compared in one batch by the stage-2 Phase C refiner.
pub const REFINER_TOP_K_PATHS: usize = 4;
/// Maximum number of suggestions returned by `convert`.
pub const MAX_SUGGESTIONS: usize = 9;
/// Penalty (1/100 nat) for an unobserved bigram pair.
pub const GEN_DELTA: i32 = 100;
/// Weight of the BERT log-probability in the reranker and ambiguity score.
pub const BETA: f32 = 0.5;
/// Cost of a user-dictionary arc, which always wins.
pub const USER_COST: i32 = 0;
/// Cost fallback when no bigram is loaded.
pub const WORST_LOGPROB: f32 = -6.0;
/// Span key stride (`start * 1000 + end`).
pub const KEY_STRIDE: u64 = 1000;
/// Score gap below which a segment is considered ambiguous (nat).
pub const AMBIGUITY_MARGIN: f32 = 2.5;
/// `p_err` gate for automatic refiner repairs.
pub const REFINER_TAU_ERR_APPLY: f32 = 0.15;
/// Minimum `fused` improvement required to apply a refiner repair.
pub const REFINER_TAU_MARGIN: f32 = 0.0;
/// `p_err` threshold for the ambiguity (beta) feature.
pub const REFINER_AMBIGUITY_ERR_THRESHOLD: f32 = 0.25;
/// Fallback log-probability for candidates the scorer did not see.
pub const REFINER_DEFAULT_LOGP: f32 = -6.0;

/// Map of span key → (surface → log probability).
pub type LogProbMap = HashMap<u64, HashMap<String, f32>>;

// ---------------------------------------------------------------------------
// Basic types
// ---------------------------------------------------------------------------

/// One lattice arc. `cost` is 1/100 nat, dictionary-derived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arc {
    pub start: usize,
    pub end: usize,
    pub surface: String,
    pub cost: i32,
    pub extra: i32,
}

impl Arc {
    /// Creates an arc with `extra = 0`.
    pub fn new(start: usize, end: usize, surface: impl Into<String>, cost: i32) -> Self {
        Arc {
            start,
            end,
            surface: surface.into(),
            cost,
            extra: 0,
        }
    }

    /// `cost + extra`.
    pub fn total(&self) -> i32 {
        self.cost + self.extra
    }
}

/// A dictionary candidate (surface + dictionary cost) for one span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArcCandidate {
    pub surface: String,
    pub cost: i32,
}

impl ArcCandidate {
    pub fn new(surface: impl Into<String>, cost: i32) -> Self {
        ArcCandidate {
            surface: surface.into(),
            cost,
        }
    }
}

/// Source of readings → candidates, in storage order.
pub trait CandidateSource {
    /// Candidates for `read[from..to]`, in storage order (Unicode order, not cost order).
    fn candidates(&self, read: &[char], from: usize, to: usize) -> Option<Vec<ArcCandidate>>;
}

/// [`Dictionary`] adapted to [`CandidateSource`], capped at `limit` candidates per span.
#[derive(Clone, Copy, Debug)]
pub struct DictionarySource<'a> {
    dictionary: &'a Dictionary,
    limit: usize,
}

impl<'a> DictionarySource<'a> {
    pub fn new(dictionary: &'a Dictionary, limit: usize) -> Self {
        DictionarySource { dictionary, limit }
    }
}

impl CandidateSource for DictionarySource<'_> {
    fn candidates(&self, read: &[char], from: usize, to: usize) -> Option<Vec<ArcCandidate>> {
        self.dictionary.candidates(read, from, to, self.limit)
    }
}

/// Bigram connection cost provider (1/100 nat). `None` when unobserved.
pub trait BigramCost {
    fn cost(&self, prev: Option<&str>, cur: &str) -> Option<i32>;
}

/// One span's scoring request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanCandidates {
    pub start: usize,
    pub end: usize,
    pub surfaces: Vec<String>,
}

/// Result of [`build_lattice`]: arcs grouped by start position.
#[derive(Clone, Debug)]
pub struct Lattice {
    pub n: usize,
    pub by_start: Vec<Vec<Arc>>,
}

impl Lattice {
    /// Arcs starting at `i`.
    pub fn arcs_at(&self, i: usize) -> &[Arc] {
        self.by_start.get(i).map(Vec::as_slice).unwrap_or(&[])
    }

    /// All arcs keyed by start position, for [`nbest`].
    pub fn by_start(&self) -> &[Vec<Arc>] {
        &self.by_start
    }
}

/// One beam state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hyp {
    pub cost: i32,
    pub surface: String,
    pub arcs: Vec<Arc>,
}

/// Span key `start * 1000 + end`.
pub fn span_key(start: usize, end: usize) -> u64 {
    start as u64 * KEY_STRIDE + end as u64
}

/// Inverse of [`span_key`].
pub fn span_bounds(key: u64) -> (usize, usize) {
    ((key / KEY_STRIDE) as usize, (key % KEY_STRIDE) as usize)
}

// ---------------------------------------------------------------------------
// Lattice construction
// ---------------------------------------------------------------------------

/// Builds the word lattice for `read`.
///
/// * Dictionary candidates are capped at `max_candidates` per span (duplicate surfaces collapsed).
///   The cap applies to the **storage order**, exactly like the reference `dictionarySource`.
/// * User-dictionary surfaces are always present with `user_cost`; if the same surface already
///   exists for that span, its cost is replaced instead of adding a second arc.
/// * A one-character unknown-word arc is added only when `(i, i+1)` has no arc with the very same
///   surface, otherwise the beam fills up with clones of identical cost.
/// * English arcs are never part of the lattice.
pub fn build_lattice(
    read: &[char],
    source: &dyn CandidateSource,
    max_span_len: usize,
    max_candidates: usize,
    unknown_cost: i32,
    user_entries: &dyn Fn(&str) -> Vec<String>,
    user_cost: i32,
) -> Lattice {
    let n = read.len();
    let mut by_start: Vec<Vec<Arc>> = vec![Vec::new(); n];

    for i in 0..n {
        let limit = n.min(i + max_span_len);
        let mut j = i + 1;
        while j <= limit {
            let mut seen: HashSet<String> = HashSet::new();
            if let Some(cands) = source.candidates(read, i, j) {
                let mut added = 0usize;
                for c in cands {
                    if added >= max_candidates {
                        break;
                    }
                    if !seen.insert(c.surface.clone()) {
                        continue;
                    }
                    by_start[i].push(Arc::new(i, j, c.surface, c.cost));
                    added += 1;
                }
            }
            let span: String = read[i..j].iter().collect();
            if j - i >= 2 && seen.len() < max_candidates {
                if let Some(num_surf) = crate::numeral::parse_compound(&span) {
                    if seen.insert(num_surf.clone()) {
                        by_start[i].push(Arc::new(
                            i,
                            j,
                            num_surf,
                            crate::numeral::DEFAULT_NUMERAL_COST,
                        ));
                    }
                }
            }
            for u in user_entries(&span) {
                let existing = by_start[i]
                    .iter()
                    .position(|a| a.end == j && a.surface == u);
                match existing {
                    Some(pos) => by_start[i][pos] = Arc::new(i, j, u, user_cost),
                    None => by_start[i].push(Arc::new(i, j, u, user_cost)),
                }
            }
            j += 1;
        }

        let ch: String = read[i..i + 1].iter().collect();
        let has_same_one_char = by_start[i]
            .iter()
            .any(|a| a.end == i + 1 && a.surface == ch);
        if !has_same_one_char {
            by_start[i].push(Arc::new(i, i + 1, ch, unknown_cost));
        }
    }

    Lattice { n, by_start }
}

// ---------------------------------------------------------------------------
// Beam search
// ---------------------------------------------------------------------------

/// Trims a beam bucket down to `beam` hypotheses, keeping the cheapest per output string.
pub fn trim_beam(mut states: Vec<Hyp>, beam: usize) -> Vec<Hyp> {
    states.sort_by_key(|h| h.cost);
    let mut out = Vec::with_capacity(beam.min(states.len()));
    let mut seen: HashSet<String> = HashSet::new();
    for h in states {
        if out.len() >= beam {
            break;
        }
        if seen.insert(h.surface.clone()) {
            out.push(h);
        }
    }
    out
}

/// Bigram-guided beam search over the lattice.
///
/// Transition cost, matching the reference `beam_search` with `dedup=False, extra=None`:
/// * user-dictionary arc → `arc.total()`
/// * sentence start → `arc.total()`
/// * observed bigram → `lm.cost(prev, cur)`
/// * unobserved bigram → `arc.total() + delta`
/// * no bigram at all → `arc.total()`
pub fn nbest(
    n: usize,
    by_start: &[Vec<Arc>],
    beam: usize,
    want: usize,
    lm: Option<&dyn BigramCost>,
    delta: i32,
    user_cost: i32,
) -> Vec<Vec<Arc>> {
    if n == 0 {
        return Vec::new();
    }
    let mut beams: Vec<Vec<Hyp>> = vec![Vec::new(); n + 1];
    beams[0].push(Hyp {
        cost: 0,
        surface: String::new(),
        arcs: Vec::new(),
    });

    for i in 0..n {
        let cur = std::mem::take(&mut beams[i]);
        if cur.is_empty() {
            continue;
        }
        let arcs = by_start.get(i).map(Vec::as_slice).unwrap_or(&[]);
        for h in trim_beam(cur, beam) {
            let prev = h.arcs.last().map(|a| a.surface.clone());
            for arc in arcs {
                let step = if arc.cost == user_cost || prev.is_none() {
                    arc.total()
                } else if let Some(lm) = lm {
                    lm.cost(prev.as_deref(), &arc.surface)
                        .unwrap_or(arc.total() + delta)
                } else {
                    arc.total()
                };
                let mut arcs_new = h.arcs.clone();
                arcs_new.push(arc.clone());
                let mut surface = h.surface.clone();
                surface.push_str(&arc.surface);
                if let Some(bucket) = beams.get_mut(arc.end) {
                    bucket.push(Hyp {
                        cost: h.cost + step,
                        surface,
                        arcs: arcs_new,
                    });
                }
            }
        }
    }

    let mut last = std::mem::take(&mut beams[n]);
    if last.is_empty() {
        return Vec::new();
    }
    last.sort_by_key(|h| h.cost);
    let mut out = Vec::with_capacity(want);
    let mut seen: HashSet<String> = HashSet::new();
    for h in last {
        if !seen.insert(h.surface) {
            continue;
        }
        out.push(h.arcs);
        if out.len() >= want {
            break;
        }
    }
    out
}

/// Builds the span → surfaces map that the stage-1 scorer sees.
///
/// Surfaces appearing in `paths` come first (insertion order, no duplicates), then the
/// remaining slots are filled from the dictionary's top candidates.
pub fn build_span_surfaces(
    paths: &[Vec<Arc>],
    read: &[char],
    source: &dyn CandidateSource,
    max_candidates: usize,
) -> IndexMap<u64, Vec<String>> {
    let mut spans: IndexMap<u64, Vec<String>> = IndexMap::new();
    for path in paths {
        for a in path {
            let list = spans.entry(span_key(a.start, a.end)).or_default();
            if list.len() < max_candidates && !list.contains(&a.surface) {
                list.push(a.surface.clone());
            }
        }
    }
    for (key, list) in spans.iter_mut() {
        let (start, end) = span_bounds(*key);
        let Some(cands) = source.candidates(read, start, end) else {
            continue;
        };
        for c in cands {
            if list.len() >= max_candidates {
                break;
            }
            if list.contains(&c.surface) {
                continue;
            }
            list.push(c.surface);
        }
    }
    spans
}

// ---------------------------------------------------------------------------
// Log-softmax & reranking
// ---------------------------------------------------------------------------

/// Log-softmax over the first `n` entries; the rest becomes [`WORST_LOGPROB`].
pub fn log_softmax(row: &[f32], n: usize) -> Vec<f32> {
    if n == 0 {
        return row.to_vec();
    }
    let n = n.min(row.len());
    let head = &row[..n];
    let mut maxv = -1e9_f32;
    for value in head {
        if *value > maxv {
            maxv = *value;
        }
    }
    let mut sum = 0.0_f64;
    for value in head {
        sum += ((value - maxv) as f64).exp();
    }
    let lse = maxv + sum.ln() as f32;
    row.iter()
        .enumerate()
        .map(|(j, v)| if j < n { v - lse } else { WORST_LOGPROB })
        .collect()
}

/// Reranks `paths` with `bigram + (-beta * logP * 100)`.
pub fn rerank(
    paths: &[Vec<Arc>],
    logp: &LogProbMap,
    lm: Option<&dyn BigramCost>,
    beta: f32,
    user_cost: i32,
    worst_log_prob: f32,
) -> Vec<Vec<Arc>> {
    rerank_scored(paths, logp, lm, beta, user_cost, worst_log_prob)
        .into_iter()
        .map(|(_, path)| path)
        .collect()
}

/// Same as [`rerank`] but keeps the stage-1 cost, sorted ascending.
pub fn rerank_scored(
    paths: &[Vec<Arc>],
    logp: &LogProbMap,
    lm: Option<&dyn BigramCost>,
    beta: f32,
    user_cost: i32,
    worst_log_prob: f32,
) -> Vec<(i32, Vec<Arc>)> {
    let mut scored: Vec<(i32, Vec<Arc>)> = Vec::with_capacity(paths.len());
    for path in paths {
        let mut c = 0i32;
        let mut prev: Option<String> = None;
        for a in path {
            if a.cost == user_cost {
                c += user_cost;
                prev = Some(a.surface.clone());
                continue;
            }
            c += match lm {
                Some(lm) => lm.cost(prev.as_deref(), &a.surface).unwrap_or(a.cost),
                None => a.cost,
            };
            let lp = logp
                .get(&span_key(a.start, a.end))
                .and_then(|m| m.get(&a.surface))
                .copied()
                .unwrap_or(worst_log_prob);
            c += (-beta * lp * 100.0_f32) as i32;
            prev = Some(a.surface.clone());
        }
        scored.push((c, path.clone()));
    }
    scored.sort_by_key(|(cost, _)| *cost);
    scored
}

// ---------------------------------------------------------------------------
// Stage 2: surface refiner integration
// ---------------------------------------------------------------------------

/// Refiner candidate list for one segment (`build_refiner_data._span_candidates`).
pub fn build_refiner_span_candidates(
    chosen: &Arc,
    dict_candidates: &[ArcCandidate],
    max_candidates: usize,
) -> Vec<ArcCandidate> {
    if max_candidates == 0 {
        return Vec::new();
    }
    let mut sorted: Vec<&ArcCandidate> = dict_candidates.iter().collect();
    sorted.sort_by_key(|c| c.cost);
    let mut out: Vec<ArcCandidate> = Vec::with_capacity(max_candidates);
    let mut seen: HashSet<String> = HashSet::new();
    for c in sorted {
        if out.len() >= max_candidates {
            break;
        }
        if !seen.insert(c.surface.clone()) {
            continue;
        }
        out.push(c.clone());
    }
    if !seen.contains(&chosen.surface) {
        if out.len() >= max_candidates {
            out.pop();
        }
        out.push(ArcCandidate::new(chosen.surface.clone(), chosen.cost));
    }
    out
}

/// `conn(prev, cur)`, falling back to the next word's unigram cost. Result is in nat.
fn conn_cost(lm: Option<&dyn BigramCost>, prev: Option<&str>, cur: &str, cur_unigram: i32) -> f32 {
    let v = prev.and_then(|p| lm.and_then(|lm| lm.cost(Some(p), cur)));
    v.unwrap_or(cur_unigram) as f32 / 100.0
}

/// Local stage-1 scores `s1_local(w, j)` in nat, larger is better.
pub fn compute_span_local_scores(
    path: &[Arc],
    span_cands: &[Vec<ArcCandidate>],
    lm: Option<&dyn BigramCost>,
    logp: Option<&LogProbMap>,
    beta: f32,
) -> Vec<Vec<f32>> {
    let mut out = Vec::with_capacity(path.len());
    for w in 0..path.len() {
        let cands = span_cands.get(w).map(Vec::as_slice).unwrap_or(&[]);
        let prev = w.checked_sub(1).map(|p| path[p].surface.as_str());
        let next = path.get(w + 1).map(|a| a.surface.as_str());
        let next_unigram = match (next, span_cands.get(w + 1)) {
            (Some(next), Some(cands)) => cands
                .iter()
                .find(|c| c.surface == next)
                .map(|c| c.cost)
                .unwrap_or(0),
            _ => 0,
        };
        let lp = logp.and_then(|m| m.get(&span_key(path[w].start, path[w].end)));

        let mut scores = Vec::with_capacity(cands.len());
        for c in cands {
            let mut local = conn_cost(lm, prev, &c.surface, c.cost);
            if let Some(next) = next {
                local += conn_cost(lm, Some(&c.surface), next, next_unigram);
            }
            local -= beta
                * lp
                    .and_then(|m| m.get(&c.surface))
                    .copied()
                    .unwrap_or(REFINER_DEFAULT_LOGP);
            scores.push(-local);
        }
        out.push(scores);
    }
    out
}

/// Result of applying the stage-2 refiner to one path.
#[derive(Clone, Debug)]
pub struct RefinerApplyResult {
    /// Path with repairs applied (identical to the input when nothing was repaired).
    pub path: Vec<Arc>,
    /// `p_err(w)` per segment.
    pub err_probs: Vec<f32>,
    /// `fused(w, j)` per segment, keyed by surface.
    pub fused_scores: Vec<HashMap<String, f32>>,
    /// Number of segments repaired.
    pub repaired_count: usize,
}

/// Numerically stable `log(sigmoid(x))` (Python `F.logsigmoid`).
pub fn log_sigmoid(x: f32) -> f32 {
    if x >= 0.0 {
        -((1.0 + (-(x as f64)).exp()).ln()) as f32
    } else {
        x - ((1.0 + (x as f64).exp()).ln()) as f32
    }
}

/// Phase C path-fusion score (`surface_refiner.fuse_path_scores`).
///
/// ```text
/// score = -w_cost * base_cost + w_head * path_logit
///       + w_err * Σ_w log σ(-err_logits[w])
///       + w_cand * Σ_{w: valid_count>=2} log p(cand_pred[w])
/// ```
#[allow(clippy::too_many_arguments)]
pub fn fuse_path_score(
    path: &[Arc],
    span_cands: &[Vec<ArcCandidate>],
    err_logits: &[f32],
    cand_logits: &[Vec<f32>],
    base_cost: f32,
    path_logit: f32,
    w_cost: f32,
    w_head: f32,
    w_err: f32,
    w_cand: f32,
) -> f32 {
    let mut s_err = 0.0_f64;
    let mut s_cand = 0.0_f64;
    for (w, arc) in path.iter().enumerate() {
        if let Some(err) = err_logits.get(w) {
            s_err += f64::from(log_sigmoid(-*err));
        }
        let cands: &[ArcCandidate] = span_cands.get(w).map(Vec::as_slice).unwrap_or(&[]);
        let Some(logits) = cand_logits.get(w) else {
            continue;
        };
        let valid: Vec<usize> = (0..cands.len().min(logits.len()))
            .filter(|j| !cands[*j].surface.trim().is_empty())
            .collect();
        if valid.len() < 2 {
            continue;
        }
        let Some(pred) = cands.iter().position(|c| c.surface == arc.surface) else {
            continue;
        };
        if !valid.contains(&pred) {
            continue;
        }
        let max_logit = valid
            .iter()
            .map(|j| f64::from(logits[*j]))
            .fold(f64::NEG_INFINITY, f64::max);
        let sum_exp: f64 = valid
            .iter()
            .map(|j| (f64::from(logits[*j]) - max_logit).exp())
            .sum();
        let log_sum_exp = max_logit + sum_exp.ln();
        s_cand += f64::from(logits[pred]) - log_sum_exp;
    }
    -w_cost * base_cost + w_head * path_logit + w_err * s_err as f32 + w_cand * s_cand as f32
}

/// Applies the refiner output to `path` (`eval_surface_refiner.condition_surface` Pass 1).
#[allow(clippy::too_many_arguments)]
pub fn apply_surface_refiner(
    path: &[Arc],
    span_cands: &[Vec<ArcCandidate>],
    s1_scores: &[Vec<f32>],
    err_probs: &[f32],
    cand_logits: &[Vec<f32>],
    gamma_cand: f32,
    tau_err_apply: f32,
    tau_margin: f32,
    user_cost: i32,
) -> RefinerApplyResult {
    let mut fused_scores: Vec<HashMap<String, f32>> = Vec::with_capacity(path.len());
    let mut out: Vec<Arc> = path.to_vec();
    let mut repaired = 0usize;

    for w in 0..path.len() {
        let arc = &path[w];
        let empty: Vec<ArcCandidate> = Vec::new();
        let cands = span_cands.get(w).unwrap_or(&empty);
        let empty_scores: Vec<f32> = Vec::new();
        let s1 = s1_scores.get(w).unwrap_or(&empty_scores);
        let logits = cand_logits.get(w).unwrap_or(&empty_scores);

        let mut valid: Vec<usize> = Vec::with_capacity(cands.len());
        let mut fused = vec![0.0_f32; cands.len()];
        for (j, c) in cands.iter().enumerate() {
            if c.surface.trim().is_empty() {
                continue;
            }
            if j >= s1.len() || j >= logits.len() {
                continue;
            }
            fused[j] = s1[j] + gamma_cand * logits[j];
            valid.push(j);
        }
        let mut map = HashMap::with_capacity(valid.len() * 2);
        for &j in &valid {
            map.insert(cands[j].surface.clone(), fused[j]);
        }
        fused_scores.push(map);

        let Some(&p) = err_probs.get(w) else {
            continue;
        };
        if arc.cost == user_cost {
            continue;
        }
        if valid.len() < 2 {
            continue;
        }
        if p < tau_err_apply {
            continue;
        }

        let mut best_j = valid[0];
        for &j in &valid {
            if fused[j] > fused[best_j] {
                best_j = j;
            }
        }
        let Some(cur_j) = cands.iter().position(|c| c.surface == arc.surface) else {
            continue;
        };
        if best_j == cur_j {
            continue;
        }
        if !valid.contains(&cur_j) {
            continue;
        }
        if fused[best_j] - fused[cur_j] < tau_margin {
            continue;
        }

        out[w] = Arc::new(
            arc.start,
            arc.end,
            cands[best_j].surface.clone(),
            cands[best_j].cost,
        );
        repaired += 1;
    }

    RefinerApplyResult {
        path: if repaired == 0 { path.to_vec() } else { out },
        err_probs: err_probs.to_vec(),
        fused_scores,
        repaired_count: repaired,
    }
}

// ---------------------------------------------------------------------------
// Segment-level helpers
// ---------------------------------------------------------------------------

/// Sorts candidates by dictionary cost (stable, so storage order breaks ties).
pub fn sort_candidates_by_cost(cands: &[ArcCandidate]) -> Vec<ArcCandidate> {
    let mut out = cands.to_vec();
    out.sort_by_key(|c| c.cost);
    out
}

/// Converts hiragana to katakana (`0x3041..=0x3096` → `+0x60`).
pub fn hira2kata(s: &str) -> String {
    s.chars()
        .map(|ch| {
            let o = ch as u32;
            if (0x3041..=0x3096).contains(&o) {
                char::from_u32(o + 0x60).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect()
}

fn desc_f32(a: f32, b: f32) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

/// Builds the candidate list of one segment. Index 0 is always `chosen_surface`.
#[allow(clippy::too_many_arguments)]
pub fn build_segment_candidates(
    chosen_surface: &str,
    user_candidates: &[String],
    english_candidate: Option<&str>,
    span_candidates: &[ArcCandidate],
    logp: Option<&HashMap<String, f32>>,
    reading: &str,
    refiner_scores: Option<&HashMap<String, f32>>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let push = |s: &str, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if !s.is_empty() && seen.insert(s.to_string()) {
            out.push(s.to_string());
        }
    };

    if !chosen_surface.is_empty() {
        push(chosen_surface, &mut out, &mut seen);
    }
    for u in user_candidates {
        push(u, &mut out, &mut seen);
    }
    if let Some(en) = english_candidate {
        push(en, &mut out, &mut seen);
    }

    let mut ordered: Vec<&ArcCandidate> = span_candidates
        .iter()
        .filter(|c| !c.surface.is_empty())
        .collect();
    match refiner_scores {
        Some(refiner) => {
            ordered.sort_by(|a, b| {
                let ra = refiner.get(&a.surface).copied().unwrap_or(f32::NEG_INFINITY);
                let rb = refiner.get(&b.surface).copied().unwrap_or(f32::NEG_INFINITY);
                desc_f32(ra, rb)
                    .then_with(|| {
                        let la = logp
                            .and_then(|m| m.get(&a.surface))
                            .copied()
                            .unwrap_or(f32::NEG_INFINITY);
                        let lb = logp
                            .and_then(|m| m.get(&b.surface))
                            .copied()
                            .unwrap_or(f32::NEG_INFINITY);
                        desc_f32(la, lb)
                    })
                    .then_with(|| a.cost.cmp(&b.cost))
            });
        }
        None => {
            ordered.sort_by(|a, b| {
                let la = logp
                    .and_then(|m| m.get(&a.surface))
                    .copied()
                    .unwrap_or(f32::NEG_INFINITY);
                let lb = logp
                    .and_then(|m| m.get(&b.surface))
                    .copied()
                    .unwrap_or(f32::NEG_INFINITY);
                desc_f32(la, lb).then_with(|| a.cost.cmp(&b.cost))
            });
        }
    }
    for c in ordered {
        push(&c.surface, &mut out, &mut seen);
    }

    push(&hira2kata(reading), &mut out, &mut seen);
    push(reading, &mut out, &mut seen);
    out
}

/// Decides whether one segment is ambiguous. Returns `(ambiguous, ambiguity_score)`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_segment_ambiguity(
    chosen_surface: &str,
    chosen_cost: i32,
    user_cost: i32,
    span_candidates: &[ArcCandidate],
    logp: Option<&HashMap<String, f32>>,
    beta: f32,
    margin_threshold: f32,
    refiner_err_prob: Option<f32>,
    refiner_err_threshold: f32,
) -> (bool, f32) {
    if chosen_cost == user_cost {
        return (false, f32::NEG_INFINITY);
    }

    let mut distinct: Vec<&str> = Vec::with_capacity(span_candidates.len());
    for c in span_candidates {
        if !distinct.contains(&c.surface.as_str()) {
            distinct.push(&c.surface);
        }
    }
    if distinct.len() <= 1 {
        return (false, f32::NEG_INFINITY);
    }

    let is_lone_hiragana = chosen_surface.chars().count() == 1
        && chosen_surface
            .chars()
            .next()
            .is_some_and(|ch| (0x3041..=0x3096).contains(&(ch as u32)));
    if is_lone_hiragana {
        return (false, f32::NEG_INFINITY);
    }

    if let Some(p_err) = refiner_err_prob {
        return (p_err >= refiner_err_threshold, p_err);
    }

    let score = |surface: &str| -> f32 {
        let cost = span_candidates
            .iter()
            .find(|c| c.surface == surface)
            .map(|c| c.cost)
            .unwrap_or(chosen_cost);
        let base = -(cost as f32 / 100.0);
        match logp.and_then(|m| m.get(surface)).copied() {
            Some(lp) => base + beta * lp,
            None => base,
        }
    };

    let chosen_score = score(chosen_surface);
    let mut alt_score = f32::NEG_INFINITY;
    for s in &distinct {
        if *s == chosen_surface {
            continue;
        }
        let sc = score(s);
        if sc > alt_score {
            alt_score = sc;
        }
    }
    if alt_score == f32::NEG_INFINITY {
        return (false, f32::NEG_INFINITY);
    }

    let margin = chosen_score - alt_score;
    (margin < margin_threshold, -margin)
}

/// First selected segment when entering word mode.
pub fn initial_segment_index(ambiguous: &[bool], scores: &[f32], beta_enabled: bool) -> usize {
    if !beta_enabled || ambiguous.is_empty() {
        return 0;
    }
    if let Some(first) = ambiguous.iter().position(|a| *a) {
        return first;
    }
    let mut best = 0usize;
    let mut best_score = f32::NEG_INFINITY;
    for (i, score) in scores.iter().enumerate() {
        if i >= ambiguous.len() {
            break;
        }
        if *score > best_score {
            best_score = *score;
            best = i;
        }
    }
    best
}

/// Next selected segment after confirming `current`; `None` means "nothing left, commit all".
pub fn next_segment_index(current: usize, ambiguous: &[bool], beta_enabled: bool) -> Option<usize> {
    if !beta_enabled {
        return if current + 1 < ambiguous.len() {
            Some(current + 1)
        } else {
            None
        };
    }
    let mut i = current + 1;
    while i < ambiguous.len() {
        if ambiguous[i] {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_sigmoid_matches_the_reference_values() {
        // log σ(0) = -ln 2, and each branch must stay finite far from zero.
        assert!((log_sigmoid(0.0) + std::f32::consts::LN_2).abs() < 1e-6);
        assert!((log_sigmoid(2.0) - (-(1.0_f64 + (-2.0_f64).exp()).ln()) as f32).abs() < 1e-6);
        assert!((log_sigmoid(-2.0) - (-2.0 - (1.0_f64 + (-2.0_f64).exp()).ln()) as f32).abs() < 1e-6);
        assert!(log_sigmoid(-100.0).is_finite());
        assert!(log_sigmoid(100.0).is_finite());
        assert!(log_sigmoid(-100.0) < -99.0);
    }

    #[test]
    fn fuse_path_score_prefers_the_candidate_the_model_favours() {
        let path = vec![Arc::new(0, 2, "今日", 1200)];
        let span_cands = vec![vec![
            ArcCandidate::new("今日", 1200),
            ArcCandidate::new("京", 900),
        ]];
        // Same base cost and path logit: only the candidate logits differ.
        let better = fuse_path_score(
            &path,
            &span_cands,
            &[0.0],
            &[vec![4.0, -1.0]],
            12.0,
            0.0,
            1.0,
            1.0,
            0.5,
            0.5,
        );
        let worse = fuse_path_score(
            &path,
            &span_cands,
            &[0.0],
            &[vec![-1.0, 4.0]],
            12.0,
            0.0,
            1.0,
            1.0,
            0.5,
            0.5,
        );
        assert!(better > worse);
        // Without the candidate term the two paths would tie.
        let tie_a = fuse_path_score(
            &path,
            &span_cands,
            &[0.0],
            &[vec![4.0, -1.0]],
            12.0,
            0.0,
            1.0,
            1.0,
            0.0,
            0.0,
        );
        let tie_b = fuse_path_score(
            &path,
            &span_cands,
            &[0.0],
            &[vec![-1.0, 4.0]],
            12.0,
            0.0,
            1.0,
            1.0,
            0.0,
            0.0,
        );
        assert!((tie_a - tie_b).abs() < 1e-6);

        // A heavy base cost and a high error probability both drag the score down.
        let costly = fuse_path_score(
            &path,
            &span_cands,
            &[0.0],
            &[vec![0.0, 0.0]],
            100.0,
            0.0,
            1.0,
            1.0,
            0.5,
            0.5,
        );
        let cheap = fuse_path_score(
            &path,
            &span_cands,
            &[0.0],
            &[vec![0.0, 0.0]],
            1.0,
            0.0,
            1.0,
            1.0,
            0.5,
            0.5,
        );
        assert!(cheap > costly);
        let err = fuse_path_score(
            &path,
            &span_cands,
            &[8.0],
            &[vec![0.0, 0.0]],
            1.0,
            0.0,
            1.0,
            1.0,
            0.5,
            0.5,
        );
        assert!(err < cheap);
    }
    use crate::dictionary::UNKNOWN_COST as DICT_UNKNOWN_COST;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    /// Tiny fake dictionary: きょう → 今日(1200)/京(900), は → 歯(1800),
    /// いい → 良い(1500), てんき → 天気(1400).
    struct FakeSource;

    impl CandidateSource for FakeSource {
        fn candidates(&self, read: &[char], from: usize, to: usize) -> Option<Vec<ArcCandidate>> {
            let span: String = read[from..to].iter().collect();
            match span.as_str() {
                "きょう" => Some(vec![
                    ArcCandidate::new("今日", 1200),
                    ArcCandidate::new("京", 900),
                ]),
                "は" => Some(vec![ArcCandidate::new("歯", 1800)]),
                "いい" => Some(vec![ArcCandidate::new("良い", 1500)]),
                "てんき" => Some(vec![ArcCandidate::new("天気", 1400)]),
                _ => None,
            }
        }
    }

    /// Bigram: 今日 → は is cheap; 京 → 歯 is awful.
    struct FakeLm;

    impl BigramCost for FakeLm {
        fn cost(&self, prev: Option<&str>, cur: &str) -> Option<i32> {
            match (prev, cur) {
                (Some("今日"), "は") => Some(10),
                (Some("京"), "歯") => Some(900),
                _ => None,
            }
        }
    }

    #[test]
    fn lattice_dedupes_and_adds_unknown_arc() {
        let read = chars("きょう");
        let lattice =
            build_lattice(&read, &FakeSource, MAX_SPAN_LEN, MAX_CANDIDATES, DICT_UNKNOWN_COST, &|_| Vec::new(), USER_COST);
        assert_eq!(lattice.n, 3);
        let first = lattice.arcs_at(0);
        // きょう (2 dictionary candidates) comes from the span (0,3), not from start 0's (0,1).
        let span3: Vec<&Arc> = first.iter().filter(|a| a.end == 3).collect();
        assert_eq!(span3.len(), 2);
        // One-character unknown arc exists exactly once.
        let one_char: Vec<&Arc> = first.iter().filter(|a| a.end == 1).collect();
        assert_eq!(one_char.len(), 1);
        assert_eq!(one_char[0].surface, "き");
        assert_eq!(one_char[0].cost, DICT_UNKNOWN_COST);
    }

    #[test]
    fn lattice_does_not_duplicate_single_char_unknown_arc() {
        let read = chars("は");
        // は → 歯 exists but the surface is not は itself, so the unknown arc is still added.
        let lattice =
            build_lattice(&read, &FakeSource, MAX_SPAN_LEN, MAX_CANDIDATES, DICT_UNKNOWN_COST, &|_| Vec::new(), USER_COST);
        let arcs = lattice.arcs_at(0);
        assert_eq!(arcs.len(), 2);
        assert!(arcs.iter().any(|a| a.surface == "は" && a.cost == DICT_UNKNOWN_COST));
        assert!(arcs.iter().any(|a| a.surface == "歯"));
    }

    #[test]
    fn single_char_dictionary_arc_suppresses_unknown_arc() {
        // The dictionary already maps は → は, so no unknown arc may be added on top of it.
        struct SelfSurface;

        impl CandidateSource for SelfSurface {
            fn candidates(&self, read: &[char], from: usize, to: usize) -> Option<Vec<ArcCandidate>> {
                let span: String = read[from..to].iter().collect();
                (span == "は").then(|| vec![ArcCandidate::new("は", 400)])
            }
        }

        let read = chars("は");
        let lattice = build_lattice(
            &read,
            &SelfSurface,
            MAX_SPAN_LEN,
            MAX_CANDIDATES,
            DICT_UNKNOWN_COST,
            &|_| Vec::new(),
            USER_COST,
        );
        let arcs = lattice.arcs_at(0);
        assert_eq!(arcs.len(), 1);
        assert_eq!(arcs[0].cost, 400);
    }

    #[test]
    fn beam_keeps_distinct_hypotheses_despite_equal_costs() {
        // Four positions with four same-cost surfaces each: clones must not crowd out the beam.
        struct Ties;

        impl CandidateSource for Ties {
            fn candidates(&self, _read: &[char], from: usize, to: usize) -> Option<Vec<ArcCandidate>> {
                (to - from == 1).then(|| {
                    ["亜", "唖", "娃", "阿"]
                        .iter()
                        .map(|s| ArcCandidate::new(*s, 100))
                        .collect()
                })
            }
        }

        let read = chars("ああああ");
        let lattice = build_lattice(
            &read,
            &Ties,
            MAX_SPAN_LEN,
            MAX_CANDIDATES,
            DICT_UNKNOWN_COST,
            &|_| Vec::new(),
            USER_COST,
        );
        let paths = nbest(lattice.n, lattice.by_start(), BEAM, 16, None, GEN_DELTA, USER_COST);
        let surfaces: Vec<String> = paths
            .iter()
            .map(|p| p.iter().map(|a| a.surface.clone()).collect())
            .collect();
        assert_eq!(surfaces.len(), 16);
        let distinct: HashSet<&String> = surfaces.iter().collect();
        assert_eq!(distinct.len(), 16, "duplicate hypotheses: {surfaces:?}");
    }

    #[test]
    fn user_entry_replaces_cost_instead_of_duplicating() {
        let read = chars("きょう");
        let user = |span: &str| -> Vec<String> {
            if span == "きょう" {
                vec!["今日".to_string(), "強".to_string()]
            } else {
                Vec::new()
            }
        };
        let lattice =
            build_lattice(&read, &FakeSource, MAX_SPAN_LEN, MAX_CANDIDATES, DICT_UNKNOWN_COST, &user, USER_COST);
        let arcs = lattice.arcs_at(0);
        let kyou: Vec<&Arc> = arcs.iter().filter(|a| a.end == 3).collect();
        // 今日 replaced (cost 0), 京 kept, 強 added.
        assert_eq!(kyou.len(), 3);
        let today = kyou.iter().find(|a| a.surface == "今日").unwrap();
        assert_eq!(today.cost, USER_COST);
        let kyou2 = kyou.iter().find(|a| a.surface == "京").unwrap();
        assert_eq!(kyou2.cost, 900);
        assert!(kyou.iter().any(|a| a.surface == "強"));
    }

    #[test]
    fn beam_search_prefers_bigram() {
        let read = chars("きょうは");
        let lattice =
            build_lattice(&read, &FakeSource, MAX_SPAN_LEN, MAX_CANDIDATES, DICT_UNKNOWN_COST, &|_| Vec::new(), USER_COST);
        let lm = FakeLm;
        let paths = nbest(lattice.n, lattice.by_start(), BEAM, WANT, Some(&lm), GEN_DELTA, USER_COST);
        assert!(!paths.is_empty());
        let best: String = paths[0].iter().map(|a| a.surface.clone()).collect();
        assert_eq!(best, "今日は");
    }

    #[test]
    fn beam_without_bigram_uses_unigram_only() {
        let read = chars("きょうは");
        let lattice =
            build_lattice(&read, &FakeSource, MAX_SPAN_LEN, MAX_CANDIDATES, DICT_UNKNOWN_COST, &|_| Vec::new(), USER_COST);
        let paths = nbest(lattice.n, lattice.by_start(), BEAM, WANT, None, GEN_DELTA, USER_COST);
        let best: String = paths[0].iter().map(|a| a.surface.clone()).collect();
        // 京 (900) beats 今日 (1200), and the dictionary 歯 (1800) beats the unknown arc は (2500).
        assert_eq!(best, "京歯");
    }

    #[test]
    fn trim_beam_dedupes_by_surface() {
        let states = vec![
            Hyp {
                cost: 10,
                surface: "A".into(),
                arcs: Vec::new(),
            },
            Hyp {
                cost: 5,
                surface: "A".into(),
                arcs: Vec::new(),
            },
            Hyp {
                cost: 7,
                surface: "B".into(),
                arcs: Vec::new(),
            },
        ];
        let kept = trim_beam(states, 8);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].cost, 5);
        assert_eq!(kept[1].surface, "B");
        assert_eq!(trim_beam(kept, 1).len(), 1);
    }

    #[test]
    fn span_surfaces_put_path_surfaces_first() {
        let read = chars("きょうは");
        let lattice =
            build_lattice(&read, &FakeSource, MAX_SPAN_LEN, MAX_CANDIDATES, DICT_UNKNOWN_COST, &|_| Vec::new(), USER_COST);
        let paths = nbest(lattice.n, lattice.by_start(), BEAM, WANT, None, GEN_DELTA, USER_COST);
        let spans = build_span_surfaces(&paths, &read, &FakeSource, MAX_CANDIDATES);
        let key = span_key(0, 3);
        let list = spans.get(&key).expect("span (0,3) scored");
        assert_eq!(list[0], paths[0][0].surface);
        assert!(list.len() <= MAX_CANDIDATES);
        assert!(list.contains(&"今日".to_string()) && list.contains(&"京".to_string()));
        // Insertion order is preserved by IndexMap.
        let ordered: Vec<u64> = spans.keys().copied().collect();
        assert_eq!(ordered[0], span_key(paths[0][0].start, paths[0][0].end));
    }

    #[test]
    fn log_softmax_matches_manual_computation() {
        let row = vec![1.0_f32, 2.0, 3.0, 99.0];
        let out = log_softmax(&row, 3);
        let maxv = 3.0_f64;
        let sum = (1.0_f64 - maxv).exp() + (2.0 - maxv).exp() + (3.0 - maxv).exp();
        let lse = maxv + sum.ln();
        for j in 0..3 {
            let expected = row[j] as f64 - lse;
            assert!((out[j] as f64 - expected).abs() < 1e-5, "j={j}");
        }
        assert_eq!(out[3], WORST_LOGPROB);
        assert_eq!(log_softmax(&row, 0), row);
    }

    #[test]
    fn rerank_adds_bert_bonus_and_respects_user_cost() {
        let path_a = vec![Arc::new(0, 3, "京", 900), Arc::new(3, 4, "は", 1800)];
        let path_b = vec![Arc::new(0, 3, "今日", 1200), Arc::new(3, 4, "は", 1800)];
        let user_path = vec![Arc::new(0, 3, "強", USER_COST)];
        let lm = FakeLm;
        let mut logp: LogProbMap = HashMap::new();
        // Huge BERT bonus for 今日 so it overcomes the 300-centinat unigram gap.
        logp.insert(
            span_key(0, 3),
            HashMap::from([("京".to_string(), -6.0_f32), ("今日".to_string(), 0.0)]),
        );
        logp.insert(
            span_key(3, 4),
            HashMap::from([("は".to_string(), 0.0_f32)]),
        );
        let scored = rerank_scored(
            &[path_a, path_b, user_path],
            &logp,
            Some(&lm),
            BETA,
            USER_COST,
            WORST_LOGPROB,
        );
        assert_eq!(scored[0].1[0].surface, "強", "user dictionary always wins");
        assert_eq!(scored[1].1[0].surface, "今日");
        assert_eq!(scored[2].1[0].surface, "京");
        // 今日 has no predecessor, so its unigram cost 1200 applies, plus lm(今日,は) = 10.
        assert_eq!(scored[1].0, 1210);
    }

    #[test]
    fn refiner_span_candidates_fill_and_replace() {
        let chosen = Arc::new(0, 2, "今日", 1200);
        let dict = vec![
            ArcCandidate::new("京", 900),
            ArcCandidate::new("今日", 1200),
            ArcCandidate::new("卿", 1300),
        ];
        let out = build_refiner_span_candidates(&chosen, &dict, 8);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].surface, "京");
        let capped = build_refiner_span_candidates(&chosen, &dict, 2);
        assert_eq!(capped.len(), 2);
        assert_eq!(capped[1].surface, "今日");

        let absent = Arc::new(0, 2, "強", USER_COST);
        let replaced = build_refiner_span_candidates(&absent, &dict, 2);
        assert_eq!(replaced.len(), 2);
        assert_eq!(replaced[1].surface, "強", "chosen replaces the last slot");
    }

    #[test]
    fn local_scores_follow_connection_and_logp() {
        let path = vec![Arc::new(0, 2, "今日", 1200), Arc::new(2, 3, "は", 1800)];
        let span_cands = vec![
            vec![
                ArcCandidate::new("京", 900),
                ArcCandidate::new("今日", 1200),
            ],
            vec![ArcCandidate::new("は", 1800)],
        ];
        let lm = FakeLm;
        let mut logp: LogProbMap = HashMap::new();
        logp.insert(
            span_key(0, 2),
            HashMap::from([("京".to_string(), -1.0_f32), ("今日".to_string(), -0.5)]),
        );
        let s1 = compute_span_local_scores(&path, &span_cands, Some(&lm), Some(&logp), BETA);
        assert_eq!(s1.len(), 2);
        // s1[0][1] (今日): conn(null,今日)=1200/100=12? no: prev is None → unigram cost of the candidate.
        let today = 12.0_f32; // 1200/100
        let conn_next = 10.0_f32 / 100.0; // lm(今日,は) = 10
        let expected = -(today + conn_next - BETA * -0.5);
        assert!((s1[0][1] - expected).abs() < 1e-4, "{} vs {expected}", s1[0][1]);
        // Last segment has no right neighbour; its span is unscored so logP falls to -6.
        let expected_last = -(10.0_f32 / 100.0 - BETA * REFINER_DEFAULT_LOGP);
        assert!((s1[1][0] - expected_last).abs() < 1e-4);
    }

    #[test]
    fn refiner_apply_repairs_only_when_confident() {
        let path = vec![Arc::new(0, 2, "今日", 1200)];
        let span_cands = vec![vec![
            ArcCandidate::new("京", 900),
            ArcCandidate::new("今日", 1200),
        ]];
        let s1 = vec![vec![0.0_f32, 0.0]];
        // 京 gets a much better candidate logit.
        let logits = vec![vec![1.0_f32, 0.0]];
        let applied = apply_surface_refiner(
            &path,
            &span_cands,
            &s1,
            &[0.9],
            &logits,
            1.0,
            REFINER_TAU_ERR_APPLY,
            REFINER_TAU_MARGIN,
            USER_COST,
        );
        assert_eq!(applied.repaired_count, 1);
        assert_eq!(applied.path[0].surface, "京");
        assert_eq!(applied.path[0].cost, 900);
        assert_eq!(applied.fused_scores[0]["京"], 1.0);

        // Low p_err: no repair.
        let applied = apply_surface_refiner(
            &path,
            &span_cands,
            &s1,
            &[0.05],
            &logits,
            1.0,
            REFINER_TAU_ERR_APPLY,
            REFINER_TAU_MARGIN,
            USER_COST,
        );
        assert_eq!(applied.repaired_count, 0);
        assert_eq!(applied.path[0].surface, "今日");

        // User entries are never rewritten.
        let user_path = vec![Arc::new(0, 2, "今日", USER_COST)];
        let applied = apply_surface_refiner(
            &user_path,
            &span_cands,
            &s1,
            &[0.9],
            &logits,
            1.0,
            REFINER_TAU_ERR_APPLY,
            REFINER_TAU_MARGIN,
            USER_COST,
        );
        assert_eq!(applied.repaired_count, 0);
    }

    #[test]
    fn segment_candidates_order_and_dedup() {
        let span = vec![
            ArcCandidate::new("京", 900),
            ArcCandidate::new("今日", 1200),
            ArcCandidate::new("今日", 1200),
        ];
        let logp = HashMap::from([("今日".to_string(), -0.1_f32), ("京".to_string(), -2.0)]);
        let out = build_segment_candidates(
            "今日",
            &["強".to_string()],
            Some("Android"),
            &span,
            Some(&logp),
            "きょう",
            None,
        );
        assert_eq!(out[0], "今日");
        assert_eq!(out[1], "強");
        assert_eq!(out[2], "Android");
        assert_eq!(out[3], "京");
        assert_eq!(out[4], "キョウ");
        assert_eq!(out[5], "きょう");
        assert_eq!(out.iter().filter(|s| *s == "今日").count(), 1);

        // Refiner scores win over logp.
        let refiner = HashMap::from([("京".to_string(), 5.0_f32), ("今日".to_string(), 1.0)]);
        let out = build_segment_candidates("今日", &[], None, &span, Some(&logp), "きょう", Some(&refiner));
        assert_eq!(out[1], "京");
    }

    #[test]
    fn ambiguity_rules() {
        let span = vec![
            ArcCandidate::new("今日", 1200),
            ArcCandidate::new("京", 900),
        ];
        // Close costs → ambiguous.
        let (amb, score) = evaluate_segment_ambiguity(
            "今日",
            1200,
            USER_COST,
            &span,
            None,
            BETA,
            AMBIGUITY_MARGIN,
            None,
            REFINER_AMBIGUITY_ERR_THRESHOLD,
        );
        assert!(amb);
        assert!((score - 3.0).abs() < 1e-4, "margin is 3 nat, score -3");

        // Big gap → confident.
        let far = vec![
            ArcCandidate::new("今日", 100),
            ArcCandidate::new("京", 5000),
        ];
        let (amb, _) = evaluate_segment_ambiguity(
            "今日",
            100,
            USER_COST,
            &far,
            None,
            BETA,
            AMBIGUITY_MARGIN,
            None,
            REFINER_AMBIGUITY_ERR_THRESHOLD,
        );
        assert!(!amb);

        // User entries, single-candidate spans and lone hiragana are never ambiguous.
        let (amb, score) = evaluate_segment_ambiguity(
            "今日",
            USER_COST,
            USER_COST,
            &span,
            None,
            BETA,
            AMBIGUITY_MARGIN,
            None,
            REFINER_AMBIGUITY_ERR_THRESHOLD,
        );
        assert!(!amb && score == f32::NEG_INFINITY);

        let (amb, _) = evaluate_segment_ambiguity(
            "は",
            DICT_UNKNOWN_COST,
            USER_COST,
            &[ArcCandidate::new("は", DICT_UNKNOWN_COST), ArcCandidate::new("歯", 1800)],
            None,
            BETA,
            AMBIGUITY_MARGIN,
            None,
            REFINER_AMBIGUITY_ERR_THRESHOLD,
        );
        assert!(!amb);

        // Refiner p_err overrides the margin rule.
        let (amb, score) = evaluate_segment_ambiguity(
            "今日",
            1200,
            USER_COST,
            &span,
            None,
            BETA,
            AMBIGUITY_MARGIN,
            Some(0.3),
            REFINER_AMBIGUITY_ERR_THRESHOLD,
        );
        assert!(amb);
        assert!((score - 0.3).abs() < 1e-6);
    }

    #[test]
    fn segment_navigation() {
        let ambiguous = vec![false, true, false, true, false, false, false, false];
        assert_eq!(initial_segment_index(&ambiguous, &[], false), 0);
        assert_eq!(initial_segment_index(&ambiguous, &[], true), 1);
        let none = vec![false; 3];
        assert_eq!(initial_segment_index(&none, &[f32::NEG_INFINITY; 3], true), 0);
        let scores = vec![0.1, 0.2, 0.3];
        assert_eq!(initial_segment_index(&none, &scores, true), 2);
        assert_eq!(next_segment_index(0, &ambiguous, false), Some(1));
        assert_eq!(next_segment_index(7, &ambiguous, false), None);
        assert_eq!(next_segment_index(1, &ambiguous, true), Some(3));
        assert_eq!(next_segment_index(3, &ambiguous, true), None);
    }

    #[test]
    fn hiragana_to_katakana() {
        assert_eq!(hira2kata("きょう"), "キョウ");
        assert_eq!(hira2kata("あんどろいど"), "アンドロイド");
        assert_eq!(hira2kata("abcー1"), "abcー1");
        assert_eq!(hira2kata(""), "");
    }

    #[test]
    fn sort_candidates_is_stable() {
        let cands = vec![
            ArcCandidate::new("空孔", 3500),
            ArcCandidate::new("空港", 900),
            ArcCandidate::new("空吭", 900),
        ];
        let sorted = sort_candidates_by_cost(&cands);
        assert_eq!(sorted[0].surface, "空港");
        assert_eq!(sorted[1].surface, "空吭");
        assert_eq!(sorted[2].surface, "空孔");
    }

    #[test]
    fn span_key_round_trip() {
        assert_eq!(span_key(7, 9), 7009);
        assert_eq!(span_bounds(7009), (7, 9));
    }

    #[test]
    fn build_lattice_adds_compound_numeral_arc_when_missing() {
        let l = build_lattice(
            &chars("せんきゅうひゃくきゅうじゅういちねん"),
            &FakeSource,
            MAX_SPAN_LEN,
            8,
            2500,
            &|_| Vec::new(),
            USER_COST,
        );
        let num_arc = l
            .arcs_at(0)
            .iter()
            .find(|a| a.end == 16 && a.surface == "1991")
            .expect("1991 numeral arc should be added");
        assert_eq!(num_arc.cost, crate::numeral::DEFAULT_NUMERAL_COST);
    }
}
