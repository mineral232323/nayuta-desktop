//! # nayuta-engine
//!
//! Desktop port of the Nayuta (v0.2.17) kana-kanji conversion engine.
//!
//! Pipeline, matching `docs/ENGINE_SPEC.md`:
//!
//! 1. [`Dictionary`] memory-maps `dict/lexicon.ndict` (`NDX2`) and builds the word lattice
//!    ([`lattice::build_lattice`]).
//! 2. [`BigramLM`] guides a beam search ([`lattice::nbest`]) over that lattice.
//! 3. [`BertScorer`] scores the spans of the surviving hypotheses
//!    ([`lattice::rerank_scored`]).
//! 4. [`SurfaceRefiner`] optionally repairs the winning surface sentence.
//! 5. [`OnlineLearner`] updates a thin layer on the frozen scorer when the user confirms.
//!
//! [`NayutaEngine`] wires those pieces together and implements [`Converter`]. Every ONNX
//! dependency is optional: without ONNX Runtime or the models the engine keeps working with
//! dictionary + bigram costs only.

#![deny(missing_debug_implementations)]

mod assets;
mod bert;
mod bigram;
mod bytes;
mod dictionary;
mod engine;
mod english;
mod english_words;
pub mod error;
pub mod lattice;
pub mod numeral;
mod unigram_vocab;
mod user_dict;
mod vocab;

pub use assets::{resolve_assets_dir, resolve_data_dir, ASSETS_ENV, DATA_ENV};
pub use bert::{
    collate_refiner_batch, encode_refiner_input, encode_refiner_input_full,
    encode_refiner_input_with_vocab, BertScorer, CollatedRefinerBatch, EncodedRefinerInput,
    OnlineLearner, OnlineLearnerState, PhiResult, RefinerInputOptions, RefinerOutput,
    RefinerPathRequest, RefinerVocab, SpanRequest, SurfaceRefiner, DEFAULT_INTRA_THREADS,
    MAX_CANDIDATES as BERT_MAX_CANDIDATES, MAX_CTX as BERT_MAX_CTX, MAX_READ as BERT_MAX_READ,
    MAX_SURF as BERT_MAX_SURF, VOCAB_TYPE_CHAR, VOCAB_TYPE_SUBWORD,
};
pub use bigram::{BigramLM, BIGRAM_MAGIC};
pub use dictionary::{Dictionary, NDICT_HEADER, NDICT_MAGIC, NDICT_VERSION, UNKNOWN_COST};
pub use engine::{open_engine, Converter, EngineConfig, NayutaEngine, Segment};
pub use english::EnglishLexicon;
pub use english_words::EnglishWordList;
pub use error::{EngineError, Result};
pub use lattice::{
    apply_surface_refiner, build_lattice, build_refiner_span_candidates, build_segment_candidates,
    build_span_surfaces, compute_span_local_scores, evaluate_segment_ambiguity, hira2kata,
    initial_segment_index, log_softmax, nbest, next_segment_index, rerank, rerank_scored,
    sort_candidates_by_cost, trim_beam, Arc, ArcCandidate, BigramCost, CandidateSource,
    DictionarySource, Hyp, Lattice, LogProbMap, RefinerApplyResult, SpanCandidates, AMBIGUITY_MARGIN,
    BEAM, BETA, GEN_DELTA, KEY_STRIDE, MAX_CANDIDATES, MAX_SPAN_LEN, MAX_SUGGESTIONS,
    REFINER_AMBIGUITY_ERR_THRESHOLD, REFINER_DEFAULT_LOGP, REFINER_TAU_ERR_APPLY, REFINER_TAU_MARGIN,
    USER_COST, WANT, WORST_LOGPROB,
};
pub use unigram_vocab::UnigramVocab;
pub use user_dict::UserDictionary;
pub use vocab::CharVocab;

/// Crate version, reported by the CLI.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
