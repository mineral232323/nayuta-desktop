//! The engine facade: dictionary + bigram search + ONNX reranking + online learning.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, RwLock};

use crate::assets::{resolve_assets_dir, resolve_data_dir};
use crate::bert::{
    BertScorer, OnlineLearner, RefinerPathRequest, SpanRequest, SurfaceRefiner, MAX_READ,
};
use crate::bigram::BigramLM;
use crate::dictionary::Dictionary;
use crate::english::EnglishLexicon;
use crate::english_words::EnglishWordList;
use crate::error::{EngineError, Result};
use crate::lattice::{
    apply_surface_refiner, build_lattice, build_refiner_span_candidates, build_segment_candidates,
    build_span_surfaces, compute_span_local_scores, evaluate_segment_ambiguity, fuse_path_score,
    hira2kata, log_softmax, nbest, rerank_scored, sort_candidates_by_cost, span_bounds, Arc,
    ArcCandidate, BigramCost, CandidateSource, DictionarySource, LogProbMap, RefinerApplyResult,
    AMBIGUITY_MARGIN, BEAM, BETA, GEN_DELTA, KEY_STRIDE, MAX_CANDIDATES, MAX_SPAN_LEN,
    MAX_SUGGESTIONS, REFINER_AMBIGUITY_ERR_THRESHOLD, REFINER_TAU_ERR_APPLY, REFINER_TAU_MARGIN,
    REFINER_TOP_K_PATHS, USER_COST, WANT, WORST_LOGPROB,
};
use crate::user_dict::UserDictionary;
use crate::vocab::CharVocab;

/// One-shot cleanup flag for homophones memorised by older auto-user-dictionary versions.
const USER_DICT_PRUNED_V1: &str = "pruned_auto_homophones_v1";

/// Surface-list depth used when deciding whether a word already exists in the system dictionary.
const KNOWN_WORD_SURFACE_LIMIT: usize = 64;

/// Whether `(reading, surface)` is already a system-dictionary / numeral / English word.
///
/// Android v0.2.23's `isKnownSystemWord`: those entries must not be memorised in the user
/// dictionary, otherwise the pinned homophone freezes the model's context decision.
fn is_known_system_word(
    dictionary: &Dictionary,
    english: Option<&EnglishLexicon>,
    reading: &str,
    surface: &str,
) -> bool {
    if reading.is_empty() || surface.is_empty() || surface == reading {
        return true;
    }
    if crate::numeral::parse_compound(reading).as_deref() == Some(surface) {
        return true;
    }
    if english.and_then(|lexicon| lexicon.lookup(reading)) == Some(surface) {
        return true;
    }
    let chars: Vec<char> = reading.chars().collect();
    let source = DictionarySource::new(dictionary, KNOWN_WORD_SURFACE_LIMIT);
    source
        .candidates(&chars, 0, chars.len())
        .unwrap_or_default()
        .iter()
        .any(|cand| cand.surface == surface)
}

/// One word of a converted sentence.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    /// Start index in the reading (characters).
    pub start: usize,
    /// End index in the reading (characters, exclusive).
    pub end: usize,
    /// Candidate surfaces; index 0 is always the adopted surface.
    pub candidates: Vec<String>,
    /// Whether the segment is a close call (likely mis-conversion).
    pub ambiguous: bool,
    /// Ambiguity score; larger means less certain.
    pub ambiguity_score: f32,
}

/// The engine contract used by the daemon and the CLI.
pub trait Converter: Send + Sync {
    fn convert(&self, reading: &str, context: &str) -> Vec<String>;
    fn segments(&self, reading: &str, context: &str) -> Vec<Segment>;
    fn candidates_for(&self, reading: &str) -> Vec<String>;
    fn learn(&self, context: &str, reading: &str, candidates: &[String], chosen: usize);

    /// Conversion that also sees the confirmed text after the cursor (Phase B/C right context).
    ///
    /// Implementations without right-context support fall back to [`Converter::convert`].
    fn convert_with_right_context(
        &self,
        reading: &str,
        context: &str,
        _right_context: &str,
    ) -> Vec<String> {
        self.convert(reading, context)
    }

    /// Segmentation that also sees the confirmed text after the cursor.
    fn segments_with_right_context(
        &self,
        reading: &str,
        context: &str,
        _right_context: &str,
    ) -> Vec<Segment> {
        self.segments(reading, context)
    }

    /// Whether a manually chosen `(reading, surface)` may be auto-registered in the user
    /// dictionary.
    ///
    /// Android v0.2.23 stopped memorising system-dictionary words: pinning a homophone there
    /// freezes the AI's context decision, so only unknown words / proper nouns are learned.
    fn should_auto_learn_user_word(&self, _reading: &str, _surface: &str) -> bool {
        true
    }

    /// Looks up an ASCII word in the English word list, returning its canonical spelling.
    fn english_word(&self, _word: &str) -> Option<String> {
        None
    }

    /// Whether any known English word starts with `prefix` (case-insensitive).
    fn has_english_prefix(&self, _prefix: &str) -> bool {
        false
    }

    /// Remembers a manually chosen `(reading, surface)` in the user dictionary.
    fn remember_user_entry(&self, _reading: &str, _surface: &str) {}
}

/// Configuration for [`NayutaEngine`].
#[derive(Clone, Debug, Default)]
pub struct EngineConfig {
    /// Explicit assets directory (`dict/`, `model/`).
    pub assets_dir: Option<PathBuf>,
    /// Explicit data directory (`user_dict.tsv`, `online_learner.json`).
    pub data_dir: Option<PathBuf>,
    /// Whether to load `dict/english.tsv` (defaults to enabled).
    pub english_enabled: Option<bool>,
    /// Whether to load `model/surface_refiner.onnx` (defaults to enabled).
    pub surface_refiner_enabled: Option<bool>,
    /// Whether to update `online_learner.json` on `learn` (defaults to enabled).
    pub online_learning_enabled: Option<bool>,
    /// ONNX Runtime intra-op thread count per session.
    ///
    /// `None` falls back to `NAYUTA_INTRA_THREADS` and then to
    /// [`DEFAULT_INTRA_THREADS`](crate::DEFAULT_INTRA_THREADS) (2).
    pub intra_threads: Option<usize>,
}

impl EngineConfig {
    /// Config pointing at a specific assets directory.
    pub fn with_assets(dir: impl Into<PathBuf>) -> Self {
        EngineConfig {
            assets_dir: Some(dir.into()),
            ..EngineConfig::default()
        }
    }

    /// Config pointing at specific assets and data directories.
    pub fn with_paths(assets: impl Into<PathBuf>, data: impl Into<PathBuf>) -> Self {
        EngineConfig {
            assets_dir: Some(assets.into()),
            data_dir: Some(data.into()),
            ..EngineConfig::default()
        }
    }
}

/// Parses a positive integer environment override.
fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
}

fn env_flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(value) => {
            let value = value.trim().to_ascii_lowercase();
            !matches!(value.as_str(), "0" | "off" | "false" | "no")
        }
        Err(_) => default,
    }
}

/// Result of the search + rerank pipeline.
struct RankedPaths {
    paths: Vec<Vec<Arc>>,
    logp: Option<LogProbMap>,
    refiner: Option<RefinerApplyResult>,
}

/// Nayuta conversion engine.
pub struct NayutaEngine {
    dictionary: Dictionary,
    bigram: Option<BigramLM>,
    english: Option<EnglishLexicon>,
    english_runtime_enabled: AtomicBool,
    english_words: RwLock<EnglishWordList>,
    user_dict: Mutex<UserDictionary>,
    vocab: CharVocab,
    scorer: Option<BertScorer>,
    refiner: Option<SurfaceRefiner>,
    refiner_runtime_enabled: AtomicBool,
    learner: Mutex<Option<OnlineLearner>>,
    online_learning_runtime_enabled: AtomicBool,
    assets_dir: PathBuf,
    data_dir: PathBuf,
}

impl fmt::Debug for NayutaEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NayutaEngine")
            .field("assets_dir", &self.assets_dir)
            .field("data_dir", &self.data_dir)
            .field("has_scorer", &self.has_scorer())
            .field("has_refiner", &self.has_refiner())
            .finish()
    }
}

impl NayutaEngine {
    /// Opens the engine from `config`, discovering assets/data directories when unset.
    pub fn open(config: EngineConfig) -> Result<Self> {
        let assets_dir = resolve_assets_dir(config.assets_dir.as_deref())?;
        let data_dir = resolve_data_dir(config.data_dir.as_deref());

        let dictionary = Dictionary::open(assets_dir.join("dict/lexicon.ndict"))?;
        let vocab = CharVocab::open(assets_dir.join("model/vocab.txt"))?;

        let bigram = match BigramLM::open(assets_dir.join("dict/bigram.bin")) {
            Ok(lm) => {
                tracing::info!("bigram loaded: {} words, {} pairs", lm.words(), lm.pairs());
                Some(lm)
            }
            Err(e) => {
                tracing::warn!("bigram unavailable ({e}); falling back to unigram costs");
                None
            }
        };

        let english_enabled = config
            .english_enabled
            .unwrap_or_else(|| env_flag("NAYUTA_ENGLISH", true));
        let english = if english_enabled {
            match EnglishLexicon::open(assets_dir.join("dict/english.tsv")) {
                Ok(lex) => {
                    tracing::info!("english lexicon loaded: {} entries", lex.len());
                    Some(lex)
                }
                Err(e) => {
                    tracing::warn!("english lexicon unavailable ({e}); disabled");
                    None
                }
            }
        } else {
            None
        };

        let intra_threads = config
            .intra_threads
            .or_else(|| env_usize("NAYUTA_INTRA_THREADS"))
            .unwrap_or(crate::bert::DEFAULT_INTRA_THREADS)
            .max(1);

        let scorer = match BertScorer::load(
            assets_dir.join("model/scorer.onnx"),
            vocab.clone(),
            Some(intra_threads),
        ) {
            Ok(scorer) => {
                tracing::info!("scorer loaded (hidden = {})", scorer.hidden());
                Some(scorer)
            }
            Err(e) => {
                tracing::warn!("scorer unavailable ({e}); running dictionary + bigram only");
                None
            }
        };

        let refiner_enabled = config
            .surface_refiner_enabled
            .unwrap_or_else(|| env_flag("NAYUTA_SURFACE_REFINER", true));
        let refiner = if refiner_enabled {
            match SurfaceRefiner::load(
                assets_dir.join("model/surface_refiner.onnx"),
                vocab.clone(),
                Some(intra_threads),
            ) {
                Ok(refiner) => refiner,
                Err(e) => {
                    tracing::warn!("surface refiner disabled after load error: {e}");
                    None
                }
            }
        } else {
            None
        };

        // The learner is always present when the scorer exports the online tensors: whether an
        // update is actually applied is the runtime `online_learning` flag's decision, so the
        // setting can be toggled without restarting the daemon.
        let online_learning = config
            .online_learning_enabled
            .unwrap_or_else(|| env_flag("NAYUTA_ONLINE_LEARNING", false));
        let learner = match &scorer {
            Some(scorer) if scorer.supports_online_learning() => {
                let mut learner =
                    OnlineLearner::load(data_dir.join("online_learner.json"), scorer.hidden());
                if let Err(e) = learner.sync_model_signature(&scorer.model_signature()) {
                    tracing::warn!("failed to reconcile the online learner with the scorer: {e}");
                }
                Some(learner)
            }
            _ => None,
        };

        let mut user_dict = UserDictionary::open(data_dir.join("user_dict.tsv"))?;
        // One-shot cleanup of homophones that older versions memorised automatically; unknown
        // words and proper nouns the user really typed stay in place.
        {
            let known = |reading: &str, surface: &str| {
                is_known_system_word(&dictionary, english.as_ref(), reading, surface)
            };
            match user_dict.prune_once(USER_DICT_PRUNED_V1, known) {
                Ok(0) => {}
                Ok(removed) => {
                    tracing::info!("pruned {removed} auto-learned system words from the user dictionary")
                }
                Err(e) => tracing::warn!("failed to prune the user dictionary: {e}"),
            }
        }
        let user_en_words = data_dir.join("en_words.txt");
        let english_words = EnglishWordList::build(english.as_ref(), Some(&user_en_words));
        tracing::info!("english word list loaded: {} words", english_words.len());

        Ok(NayutaEngine {
            dictionary,
            bigram,
            english_runtime_enabled: AtomicBool::new(english.is_some()),
            english,
            english_words: RwLock::new(english_words),
            user_dict: Mutex::new(user_dict),
            vocab,
            scorer,
            refiner_runtime_enabled: AtomicBool::new(refiner.is_some()),
            refiner,
            learner: Mutex::new(learner),
            online_learning_runtime_enabled: AtomicBool::new(online_learning),
            assets_dir,
            data_dir,
        })
    }

    /// Assets directory in use.
    pub fn assets_dir(&self) -> &Path {
        &self.assets_dir
    }

    /// Data directory in use.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Whether `model/scorer.onnx` was loaded.
    pub fn has_scorer(&self) -> bool {
        self.scorer.is_some()
    }

    /// Whether `model/surface_refiner.onnx` was loaded.
    pub fn has_refiner(&self) -> bool {
        self.refiner.is_some()
    }

    /// Enables or disables `dict/english.tsv` suggestions during Japanese conversion at runtime.
    pub fn set_english_enabled(&self, enabled: bool) {
        self.english_runtime_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Whether `dict/english.tsv` suggestions are currently active.
    pub fn is_english_enabled(&self) -> bool {
        self.english.is_some() && self.english_runtime_enabled.load(Ordering::Relaxed)
    }

    /// Enables or disables stage-2 `SurfaceRefiner` reranking at runtime.
    pub fn set_surface_refiner_enabled(&self, enabled: bool) {
        self.refiner_runtime_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Whether stage-2 `SurfaceRefiner` reranking is currently active.
    pub fn is_surface_refiner_enabled(&self) -> bool {
        self.refiner.is_some() && self.refiner_runtime_enabled.load(Ordering::Relaxed)
    }

    /// Enables or disables online learning at runtime (learning is skipped when off).
    pub fn set_online_learning_enabled(&self, enabled: bool) {
        self.online_learning_runtime_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Whether online learning is currently applied to confirmed conversions.
    pub fn is_online_learning_enabled(&self) -> bool {
        self.lock_learner().is_some() && self.online_learning_runtime_enabled.load(Ordering::Relaxed)
    }

    /// Whether the loaded scorer supports online learning (`w`/`extra`/`phi` tensors).
    pub fn supports_online_learning(&self) -> bool {
        self.scorer
            .as_ref()
            .is_some_and(BertScorer::supports_online_learning)
            && self.lock_learner().is_some()
    }

    /// Number of applied online-learning updates.
    pub fn online_update_count(&self) -> u64 {
        self.lock_learner()
            .as_ref()
            .map(OnlineLearner::update_count)
            .unwrap_or(0)
    }

    /// Tokenizer shared by the scorer and the refiner.
    pub fn vocab(&self) -> &CharVocab {
        &self.vocab
    }

    /// Hidden dimension of the online learner (0 without a scorer).
    pub fn scorer_hidden(&self) -> usize {
        self.scorer.as_ref().map(BertScorer::hidden).unwrap_or(0)
    }

    /// Number of user dictionary entries.
    pub fn user_dict_len(&self) -> usize {
        self.lock_user_dict().len()
    }

    /// User dictionary candidates for `reading`.
    pub fn user_dict_entries(&self, reading: &str) -> Vec<String> {
        self.lock_user_dict().entries(reading)
    }

    /// Adds a user dictionary entry and persists it.
    pub fn add_user_entry(&self, reading: &str, surface: &str) -> Result<bool> {
        // A single guard spans mutate + persist so concurrent daemon requests cannot interleave
        // between the in-memory change and the file write.
        let mut dict = self.lock_user_dict();
        let changed = dict.add(reading, surface);
        if changed {
            dict.save()?;
        }
        Ok(changed)
    }

    /// Removes a user dictionary entry and persists the change.
    pub fn remove_user_entry(&self, reading: &str, surface: &str) -> Result<bool> {
        let mut dict = self.lock_user_dict();
        let changed = dict.remove(reading, surface);
        if changed {
            dict.save()?;
        }
        Ok(changed)
    }

    /// All user dictionary entries, sorted by reading.
    pub fn user_dict_all_entries(&self) -> Vec<(String, String)> {
        self.lock_user_dict().all_entries()
    }

    /// Imports `reading\tsurface` lines into the user dictionary.
    pub fn import_user_dict_tsv(&self, tsv: &str) -> Result<usize> {
        let mut dict = self.lock_user_dict();
        let added = dict.import_tsv(tsv);
        if added > 0 {
            dict.save()?;
        }
        Ok(added)
    }

    /// Clears the user dictionary.
    pub fn clear_user_dict(&self) -> Result<()> {
        let mut dict = self.lock_user_dict();
        dict.clear();
        dict.save()
    }

    /// Exports the user dictionary as `reading\tsurface\n` TSV text.
    pub fn export_user_dict_tsv(&self) -> String {
        self.lock_user_dict().to_tsv()
    }

    /// Resets the online-learning weights.
    pub fn reset_online_learning(&self) -> Result<()> {
        if let Some(learner) = self.lock_learner().as_mut() {
            learner.reset()?;
        }
        Ok(())
    }

    /// Exports the online-learning JSON state (matching the Android export format).
    pub fn export_online_learning_json(&self) -> Result<String> {
        let guard = self.lock_learner();
        if let Some(learner) = guard.as_ref() {
            return Ok(learner.to_json());
        }
        let path = self.data_dir.join("online_learner.json");
        let hidden = self.scorer.as_ref().map(BertScorer::hidden).unwrap_or(384);
        Ok(OnlineLearner::load(path, hidden).to_json())
    }

    /// Imports an online-learning JSON document, persists it, and returns the new update count.
    pub fn import_online_learning_json(&self, json: &str) -> Result<u64> {
        let mut guard = self.lock_learner();
        let Some(learner) = guard.as_mut() else {
            return Err(EngineError::other(
                "online learner is unavailable (scorer not loaded or disabled)",
            ));
        };
        if !learner.import_json(json) {
            return Err(EngineError::other(
                "invalid online learner JSON (type or hidden dimension mismatch)",
            ));
        }
        // An explicit import is trusted as-is, even when the file predates the current
        // update-rule generation.
        learner.mark_current_generation();
        learner.save()?;
        Ok(learner.update_count())
    }

    /// Number of words in the active English word list.
    pub fn english_word_count(&self) -> usize {
        self.english_words
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Reads `<data_dir>/en_words.txt` (returns an empty string if it does not exist yet).
    pub fn read_user_english_words(&self) -> Result<String> {
        let path = self.data_dir.join("en_words.txt");
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(EngineError::Io { path, source: e }),
        }
    }

    /// Atomically saves `<data_dir>/en_words.txt` and reloads the in-memory English word list.
    pub fn write_user_english_words(&self, content: &str) -> Result<()> {
        let path = self.data_dir.join("en_words.txt");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| EngineError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let tmp = self
            .data_dir
            .join(format!("en_words.txt.tmp.{}", std::process::id()));
        std::fs::write(&tmp, content).map_err(|source| EngineError::Io {
            path: tmp.clone(),
            source,
        })?;
        std::fs::rename(&tmp, &path).map_err(|source| EngineError::Io {
            path: path.clone(),
            source,
        })?;
        let rebuilt = EnglishWordList::build(self.english.as_ref(), Some(&path));
        *self
            .english_words
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = rebuilt;
        Ok(())
    }

    fn lock_user_dict(&self) -> MutexGuard<'_, UserDictionary> {
        self.user_dict
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_learner(&self) -> MutexGuard<'_, Option<OnlineLearner>> {
        self.learner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Dictionary candidates for a single word (`cost` ascending).
    fn dictionary_candidates(&self, reading: &str, limit: usize) -> Vec<ArcCandidate> {
        let chars: Vec<char> = reading.chars().collect();
        if chars.is_empty() {
            return Vec::new();
        }
        let source = DictionarySource::new(&self.dictionary, limit);
        source.candidates(&chars, 0, chars.len()).unwrap_or_default()
    }

    fn max_span_len(&self) -> usize {
        self.dictionary.max_reading_length().min(MAX_SPAN_LEN)
    }

    fn ranked_paths(&self, reading: &str, context: &str, right_context: &str) -> RankedPaths {
        let chars: Vec<char> = reading.chars().collect();
        if chars.is_empty() {
            return RankedPaths {
                paths: Vec::new(),
                logp: None,
                refiner: None,
            };
        }
        let source = DictionarySource::new(&self.dictionary, MAX_CANDIDATES);
        let lattice = build_lattice(
            &chars,
            &source,
            self.max_span_len(),
            MAX_CANDIDATES,
            self.dictionary.unknown_cost(),
            &|span| self.lock_user_dict().entries(span),
            USER_COST,
        );

        let lm = self.bigram.as_ref().map(|lm| lm as &dyn BigramCost);
        let paths = nbest(
            lattice.n,
            lattice.by_start(),
            BEAM,
            WANT,
            lm,
            GEN_DELTA,
            USER_COST,
        );
        if paths.is_empty() {
            return RankedPaths {
                paths,
                logp: None,
                refiner: None,
            };
        }
        let Some(scorer) = self.scorer.as_ref() else {
            return RankedPaths {
                paths,
                logp: None,
                refiner: None,
            };
        };
        match self.rerank_paths(
            scorer,
            context,
            right_context,
            reading,
            &chars,
            &source,
            paths.clone(),
            lm,
        ) {
            Ok(ranked) => ranked,
            Err(e) => {
                tracing::warn!("rerank failed ({e}); using unigram order");
                RankedPaths {
                    paths,
                    logp: None,
                    refiner: None,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rerank_paths(
        &self,
        scorer: &BertScorer,
        context: &str,
        right_context: &str,
        reading: &str,
        chars: &[char],
        source: &DictionarySource<'_>,
        paths: Vec<Vec<Arc>>,
        lm: Option<&dyn BigramCost>,
    ) -> Result<RankedPaths> {
        let spans = build_span_surfaces(&paths, chars, source, MAX_CANDIDATES);
        // The scorer only embeds the first `MAX_READ` characters of the reading. Spans that reach
        // past that window are deliberately left unscored (no `logP` entry), so `rerank_scored`
        // falls back to `WORST_LOGPROB` for them instead of sending out-of-range positions to
        // ONNX.
        let read_len = reading.chars().count().min(MAX_READ);
        let keys: Vec<u64> = spans
            .keys()
            .copied()
            .filter(|key| {
                let (start, end) = span_bounds(*key);
                start < end && start < read_len && end <= read_len
            })
            .collect();
        let requests: Vec<SpanRequest> = keys
            .iter()
            .map(|key| {
                let (start, end) = ((key / KEY_STRIDE) as usize, (key % KEY_STRIDE) as usize);
                SpanRequest::new(start, end, spans.get(key).cloned().unwrap_or_default())
            })
            .collect();

        // The thin layer only corrects the scorer while online learning is enabled.
        let weights = if self.online_learning_runtime_enabled.load(Ordering::Relaxed) {
            let guard = self.lock_learner();
            guard
                .as_ref()
                .map(|learner| learner.w().to_vec())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let raw = scorer.score(context, reading, &requests, MAX_CANDIDATES, &weights)?;

        let mut logp: LogProbMap = HashMap::with_capacity(keys.len());
        for (i, key) in keys.iter().enumerate() {
            let surfaces = spans.get(key).cloned().unwrap_or_default();
            let row = raw.get(i).cloned().unwrap_or_default();
            let lps = log_softmax(&row, surfaces.len());
            let mut map = HashMap::with_capacity(surfaces.len() * 2);
            for (j, surface) in surfaces.iter().enumerate() {
                map.insert(surface.clone(), lps.get(j).copied().unwrap_or(WORST_LOGPROB));
            }
            logp.insert(*key, map);
        }

        let stage1 = rerank_scored(&paths, &logp, lm, BETA, USER_COST, WORST_LOGPROB);
        let Some(refiner) = self
            .refiner
            .as_ref()
            .filter(|_| self.refiner_runtime_enabled.load(Ordering::Relaxed))
        else {
            return Ok(RankedPaths {
                paths: stage1.into_iter().map(|(_, path)| path).collect(),
                logp: Some(logp),
                refiner: None,
            });
        };
        let top_paths: Vec<(i32, Vec<Arc>)> = stage1
            .iter()
            .take(REFINER_TOP_K_PATHS)
            .filter(|(_, path)| !path.is_empty())
            .cloned()
            .collect();
        if top_paths.is_empty() {
            return Ok(RankedPaths {
                paths: stage1.into_iter().map(|(_, path)| path).collect(),
                logp: Some(logp),
                refiner: None,
            });
        }

        // Build the candidate list, local `s1` scores and readings for every top path so the
        // model can compare them in one batch (Phase C).
        let mut path_span_cands: Vec<Vec<Vec<ArcCandidate>>> = Vec::with_capacity(top_paths.len());
        let mut path_s1_scores: Vec<Vec<Vec<f32>>> = Vec::with_capacity(top_paths.len());
        let mut path_requests: Vec<RefinerPathRequest> = Vec::with_capacity(top_paths.len());
        for (_, cand_path) in &top_paths {
            let span_cands: Vec<Vec<ArcCandidate>> = cand_path
                .iter()
                .map(|a| {
                    let mut base_cands = source.candidates(chars, a.start, a.end).unwrap_or_default();
                    if a.end - a.start >= 2 && base_cands.len() < refiner.max_candidates() {
                        let span_read: String = chars[a.start..a.end].iter().collect();
                        if let Some(num_surf) = crate::numeral::parse_compound(&span_read) {
                            if !base_cands.iter().any(|c| c.surface == num_surf) {
                                base_cands.push(ArcCandidate::new(
                                    num_surf,
                                    crate::numeral::DEFAULT_NUMERAL_COST,
                                ));
                            }
                        }
                    }
                    build_refiner_span_candidates(a, &base_cands, refiner.max_candidates())
                })
                .collect();
            let s1 = compute_span_local_scores(cand_path, &span_cands, lm, Some(&logp), BETA);
            path_requests.push(RefinerPathRequest {
                surfaces: cand_path.iter().map(|a| a.surface.clone()).collect(),
                span_readings: cand_path
                    .iter()
                    .map(|a| chars[a.start.min(chars.len())..a.end.min(chars.len())].iter().collect())
                    .collect(),
                candidates: span_cands
                    .iter()
                    .map(|cands| cands.iter().map(|c| c.surface.clone()).collect())
                    .collect(),
            });
            path_span_cands.push(span_cands);
            path_s1_scores.push(s1);
        }

        let outputs = match refiner.refine_batch(context, right_context, &path_requests) {
            Ok(outputs) => outputs,
            Err(e) => {
                tracing::warn!("stage 2 refiner failed ({e}); using stage 1");
                return Ok(RankedPaths {
                    paths: stage1.into_iter().map(|(_, path)| path).collect(),
                    logp: Some(logp),
                    refiner: None,
                });
            }
        };
        if outputs.len() < top_paths.len() {
            return Ok(RankedPaths {
                paths: stage1.into_iter().map(|(_, path)| path).collect(),
                logp: Some(logp),
                refiner: None,
            });
        }

        let (w_cost, w_head, w_err, w_cand) = refiner.path_weights();
        let mut best_idx = 0usize;
        let mut best_score = f32::NEG_INFINITY;
        let mut best_applied: Option<RefinerApplyResult> = None;
        for (idx, (cost_centi, cand_path)) in top_paths.iter().enumerate() {
            let output = &outputs[idx];
            let applied = apply_surface_refiner(
                cand_path,
                &path_span_cands[idx],
                &path_s1_scores[idx],
                &output.err_probs,
                &output.cand_logits,
                refiner.gamma_cand(),
                REFINER_TAU_ERR_APPLY,
                REFINER_TAU_MARGIN,
                USER_COST,
            );
            let score = fuse_path_score(
                cand_path,
                &path_span_cands[idx],
                &output.err_logits,
                &output.cand_logits,
                (*cost_centi as f32) / 100.0,
                output.path_logit,
                w_cost,
                w_head,
                w_err,
                w_cand,
            );
            if best_applied.is_none() || score > best_score {
                best_score = score;
                best_idx = idx;
                best_applied = Some(applied);
            }
        }
        let Some(applied) = best_applied else {
            return Ok(RankedPaths {
                paths: stage1.into_iter().map(|(_, path)| path).collect(),
                logp: Some(logp),
                refiner: None,
            });
        };

        let mut merged: Vec<Vec<Arc>> = Vec::with_capacity(stage1.len() + 1);
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        if best_idx > 0 || applied.repaired_count > 0 {
            let key = join_surfaces(&applied.path);
            if seen.insert(key) {
                merged.push(applied.path.clone());
            }
        }
        for (_, path) in &stage1 {
            let key = join_surfaces(path);
            if seen.insert(key) {
                merged.push(path.clone());
            }
        }

        Ok(RankedPaths {
            paths: merged,
            logp: Some(logp),
            refiner: Some(applied),
        })
    }

    /// Runs the pipeline and returns the ranked candidate sentences.
    fn ranked_sentences(&self, reading: &str, context: &str, right_context: &str) -> Vec<String> {
        self.ranked_paths(reading, context, right_context)
            .paths
            .iter()
            .map(|path| join_surfaces(path))
            .collect()
    }

    /// Softmax over `logits + extra`.
    fn learn_span(&self, context: &str, reading: &str, candidates: &[String], chosen: usize) {
        if !self.online_learning_runtime_enabled.load(Ordering::Relaxed) {
            return;
        }
        // A single candidate carries no preference signal; Android skips those too.
        if reading.is_empty() || candidates.len() < 2 || chosen >= candidates.len() {
            return;
        }
        if candidates.len() > MAX_CANDIDATES {
            return;
        }
        let Some(scorer) = self.scorer.as_ref() else {
            return;
        };
        let mut guard = self.lock_learner();
        let Some(learner) = guard.as_mut() else {
            return;
        };
        let span = SpanRequest::new(0, reading.chars().count(), candidates.to_vec());
        let weights = learner.w().to_vec();
        let result = match scorer.phi_for_span(context, reading, &span, MAX_CANDIDATES, &weights) {
            Ok(Some(result)) => result,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("online learning forward pass failed: {e}");
                return;
            }
        };

        let n = candidates.len();
        let mut scores = Vec::with_capacity(n);
        for k in 0..n {
            let logit = result.logits.get(k).copied().unwrap_or(0.0);
            let extra = result.extra.get(k).copied().unwrap_or(0.0);
            scores.push(logit + extra);
        }
        let maxv = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let sum: f64 = scores.iter().map(|v| ((v - maxv) as f64).exp()).sum();
        let probs: Vec<f32> = scores
            .iter()
            .map(|v| (((v - maxv) as f64).exp() / sum) as f32)
            .collect();

        if let Err(e) = learner.update(&result.phi, &probs, chosen) {
            tracing::warn!("failed to persist online learning update: {e}");
        }
    }
}

fn join_surfaces(path: &[Arc]) -> String {
    let mut out = String::new();
    for arc in path {
        out.push_str(&arc.surface);
    }
    out
}

fn span_of(chars: &[char], arc: &Arc) -> String {
    chars
        .get(arc.start..arc.end)
        .map(|s| s.iter().collect())
        .unwrap_or_default()
}

impl Converter for NayutaEngine {
    fn convert(&self, reading: &str, context: &str) -> Vec<String> {
        self.convert_with_right_context(reading, context, "")
    }

    fn convert_with_right_context(
        &self,
        reading: &str,
        context: &str,
        right_context: &str,
    ) -> Vec<String> {
        if reading.is_empty() {
            return Vec::new();
        }
        let ranked = self.ranked_sentences(reading, context, right_context);
        let mut out: Vec<String> = Vec::new();
        for sentence in ranked {
            if out.len() >= MAX_SUGGESTIONS {
                break;
            }
            if !out.contains(&sentence) {
                out.push(sentence);
            }
        }
        if self.english_runtime_enabled.load(Ordering::Relaxed) {
            if let Some(english) = self.english.as_ref() {
                if !out.is_empty() && out.len() < MAX_SUGGESTIONS {
                    if let Some(surface) = english.lookup(reading) {
                        if !out.iter().any(|s| s == surface) {
                            out.push(surface.to_string());
                        }
                    }
                }
            }
        }
        if out.is_empty() {
            out.push(reading.to_string());
        }
        out
    }

    fn segments(&self, reading: &str, context: &str) -> Vec<Segment> {
        self.segments_with_right_context(reading, context, "")
    }

    fn segments_with_right_context(
        &self,
        reading: &str,
        context: &str,
        right_context: &str,
    ) -> Vec<Segment> {
        if reading.is_empty() {
            return Vec::new();
        }
        let ranked = self.ranked_paths(reading, context, right_context);
        let Some(best) = ranked.paths.first() else {
            return Vec::new();
        };
        if best.is_empty() {
            return Vec::new();
        }
        let chars: Vec<char> = reading.chars().collect();
        let source = DictionarySource::new(&self.dictionary, MAX_CANDIDATES);

        best.iter()
            .enumerate()
            .map(|(i, arc)| {
                let span = span_of(&chars, arc);
                let logp = ranked
                    .logp
                    .as_ref()
                    .and_then(|m| m.get(&crate::lattice::span_key(arc.start, arc.end)));
                let span_cands = source.candidates(&chars, arc.start, arc.end).unwrap_or_default();
                let refiner_err_prob = ranked
                    .refiner
                    .as_ref()
                    .and_then(|r| r.err_probs.get(i))
                    .copied();
                let (ambiguous, ambiguity_score) = evaluate_segment_ambiguity(
                    &arc.surface,
                    arc.cost,
                    USER_COST,
                    &span_cands,
                    logp,
                    BETA,
                    AMBIGUITY_MARGIN,
                    refiner_err_prob,
                    REFINER_AMBIGUITY_ERR_THRESHOLD,
                );
                let refiner_scores = ranked
                    .refiner
                    .as_ref()
                    .and_then(|r| r.fused_scores.get(i));
                Segment {
                    start: arc.start,
                    end: arc.end,
                    candidates: build_segment_candidates(
                        &arc.surface,
                        &self.lock_user_dict().entries(&span),
                        if self.english_runtime_enabled.load(Ordering::Relaxed) {
                            self.english.as_ref().and_then(|e| e.lookup(&span))
                        } else {
                            None
                        },
                        &span_cands,
                        logp,
                        &span,
                        refiner_scores,
                    ),
                    ambiguous,
                    ambiguity_score,
                }
            })
            .collect()
    }

    fn candidates_for(&self, reading: &str) -> Vec<String> {
        if reading.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::new();
        let push = |surface: &str, out: &mut Vec<String>| {
            if !surface.is_empty() && !out.iter().any(|s| s == surface) {
                out.push(surface.to_string());
            }
        };
        for entry in self.lock_user_dict().entries(reading) {
            push(&entry, &mut out);
        }
        if self.english_runtime_enabled.load(Ordering::Relaxed) {
            if let Some(surface) = self.english.as_ref().and_then(|e| e.lookup(reading)) {
                push(surface, &mut out);
            }
        }
        for cand in sort_candidates_by_cost(&self.dictionary_candidates(reading, MAX_CANDIDATES)) {
            push(&cand.surface, &mut out);
        }
        push(&hira2kata(reading), &mut out);
        if let Some(num_surf) = crate::numeral::parse_compound(reading) {
            push(&num_surf, &mut out);
        }
        push(reading, &mut out);
        out
    }

    fn learn(&self, context: &str, reading: &str, candidates: &[String], chosen: usize) {
        self.learn_span(context, reading, candidates, chosen);
    }

    fn english_word(&self, word: &str) -> Option<String> {
        self.english_words
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lookup(word)
            .map(str::to_string)
    }

    fn has_english_prefix(&self, prefix: &str) -> bool {
        self.english_words
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_prefix(prefix)
    }

    fn should_auto_learn_user_word(&self, reading: &str, surface: &str) -> bool {
        if reading.is_empty() || surface.is_empty() {
            return false;
        }
        !is_known_system_word(&self.dictionary, self.english.as_ref(), reading, surface)
    }

    fn remember_user_entry(&self, reading: &str, surface: &str) {
        let mut dict = self.lock_user_dict();
        if dict.promote(reading, surface) {
            if let Err(err) = dict.save() {
                tracing::warn!("failed to persist remembered user entry: {err}");
            }
        }
    }
}

/// Convenience wrapper that builds an engine from an assets/data pair.
pub fn open_engine(assets: Option<&Path>, data: Option<&Path>) -> Result<NayutaEngine> {
    if let Some(assets) = assets {
        if !assets.is_dir() {
            return Err(EngineError::AssetsDirMissing(assets.display().to_string()));
        }
    }
    NayutaEngine::open(EngineConfig {
        assets_dir: assets.map(Path::to_path_buf),
        data_dir: data.map(Path::to_path_buf),
        ..EngineConfig::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        assets: PathBuf,
        data: PathBuf,
    }

    /// Dictionary (Unicode order per reading): きょう → 今日(1200), 京(900); は → 歯(1800)
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets");
        let data = dir.path().join("data");
        std::fs::create_dir_all(assets.join("dict")).unwrap();
        std::fs::create_dir_all(assets.join("model")).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        // Readings sorted by UTF-16 order: きょう (0x304D...) < は (0x306F...).
        let dict = Dictionary::pack_for_test(
            &["きょう", "は"],
            &["今日", "京", "歯"],
            &[1200, 900, 1800],
            &[0, 2],
            &[2, 1],
        )
        .unwrap();
        std::fs::write(assets.join("dict/lexicon.ndict"), dict.as_bytes()).unwrap();

        let bigram = BigramLM::pack_for_test(
            &["今日", "京", "歯"],
            &[0, 1, 1, 1],
            &[2],
            &[50],
        )
        .unwrap();
        std::fs::write(assets.join("dict/bigram.bin"), bigram.as_bytes()).unwrap();

        std::fs::write(
            assets.join("model/vocab.txt"),
            "[PAD]\n[UNK]\n[CLS]\n[SEP]\nき\nょ\nう\nは\n",
        )
        .unwrap();

        Fixture {
            _dir: dir,
            assets,
            data,
        }
    }

    fn engine(fixture: &Fixture) -> NayutaEngine {
        NayutaEngine::open(EngineConfig::with_paths(&fixture.assets, &fixture.data)).unwrap()
    }

    #[test]
    fn engine_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<NayutaEngine>();
        assert_send_sync::<Box<dyn Converter>>();
    }

    #[test]
    fn engine_without_onnx_falls_back_to_dictionary() {
        let fixture = fixture();
        let engine = engine(&fixture);
        assert!(!engine.has_scorer());
        assert!(!engine.has_refiner());
        assert_eq!(engine.online_update_count(), 0);
        assert_eq!(engine.user_dict_len(), 0);
        let out = engine.convert("きょうは", "");
        assert!(!out.is_empty());
        assert!(out.iter().any(|s| s == "今日は" || s == "京は" || s == "きょうは"));
        assert_eq!(engine.convert("", ""), Vec::<String>::new());
    }

    #[test]
    fn segments_cover_the_reading_in_order() {
        let fixture = fixture();
        let engine = engine(&fixture);
        let segments = engine.segments("きょうは", "");
        assert!(!segments.is_empty());
        assert_eq!(segments.first().unwrap().start, 0);
        assert_eq!(segments.last().unwrap().end, 4);
        for (i, segment) in segments.iter().enumerate() {
            assert!(segment.start < segment.end);
            assert!(!segment.candidates.is_empty());
            if i > 0 {
                assert_eq!(segments[i - 1].end, segment.start);
            }
        }
        // The full surface is the concatenation of the adopted candidates.
        let joined: String = segments
            .iter()
            .map(|s| s.candidates[0].clone())
            .collect();
        assert!(engine.convert("きょうは", "").contains(&joined));
    }

    #[test]
    fn auto_user_dict_skips_words_the_system_dictionary_already_knows() {
        let fixture = fixture();
        let engine = engine(&fixture);

        // Existing dictionary words, numerals and the bare reading must not be memorised:
        // pinning them would freeze the model's context decision.
        assert!(!engine.should_auto_learn_user_word("きょう", "今日"));
        assert!(!engine.should_auto_learn_user_word("きょう", "京"));
        assert!(!engine.should_auto_learn_user_word("さんびゃく", "300"));
        assert!(!engine.should_auto_learn_user_word("きょう", "きょう"));
        // Unknown words and proper nouns still are.
        assert!(engine.should_auto_learn_user_word("きょう", "強"));
        assert!(engine.should_auto_learn_user_word("たろう", "太郎"));
        assert!(!engine.should_auto_learn_user_word("", "太郎"));
    }

    #[test]
    fn right_context_conversion_matches_the_plain_path_without_a_model() {
        let fixture = fixture();
        let engine = engine(&fixture);
        assert_eq!(
            engine.convert_with_right_context("きょうは", "あ", "です。"),
            engine.convert("きょうは", "あ")
        );
        assert_eq!(
            engine.segments_with_right_context("きょうは", "", "です").len(),
            engine.segments("きょうは", "").len()
        );
    }

    #[test]
    fn one_shot_user_dictionary_cleanup_removes_known_homophones_once() {
        let fixture = fixture();
        // Simulate a user dictionary written by a version that memorised every manual pick.
        std::fs::write(
            fixture.data.join("user_dict.tsv"),
            "きょう\t京\nきょう\t強\n",
        )
        .unwrap();

        let engine = engine(&fixture);
        assert_eq!(
            engine.user_dict_all_entries(),
            vec![("きょう".to_string(), "強".to_string())],
            "the dictionary homophone is dropped, the unknown word stays"
        );
        assert!(fixture.data.join("user_dict.tsv.flags").exists());

        // A word the user re-adds afterwards is kept: the cleanup only runs once.
        assert!(engine.add_user_entry("きょう", "京").unwrap());
        let reopened = open_engine(Some(&fixture.assets), Some(&fixture.data)).unwrap();
        assert_eq!(reopened.user_dict_len(), 2);
    }

    #[test]
    fn online_learning_defaults_to_off_and_only_trains_when_enabled() {
        let fixture = fixture();
        let engine = engine(&fixture);
        assert!(!engine.is_online_learning_enabled());
        engine.set_online_learning_enabled(true);
        // Without a scorer there is no learner, so the toggle stays off.
        assert!(!engine.is_online_learning_enabled());
    }

    #[test]
    fn candidates_for_sorts_by_cost_and_adds_fallbacks() {
        let fixture = fixture();
        let engine = engine(&fixture);
        let cands = engine.candidates_for("きょう");
        assert_eq!(cands[0], "京", "cheapest dictionary candidate first");
        assert!(cands.contains(&"今日".to_string()));
        assert!(cands.contains(&"キョウ".to_string()));
        assert!(cands.ends_with(&["きょう".to_string()]));
        assert!(engine.candidates_for("").is_empty());

        let num_cands = engine.candidates_for("さんびゃく");
        assert!(num_cands.contains(&"300".to_string()));
        assert!(!engine.candidates_for("に").contains(&"2".to_string()));
    }

    #[test]
    fn user_dictionary_is_prioritised_and_persisted() {
        let fixture = fixture();
        let engine = engine(&fixture);
        assert!(engine.add_user_entry("きょう", "強").unwrap());
        assert!(!engine.add_user_entry("きょう", "強").unwrap());
        assert_eq!(engine.user_dict_len(), 1);
        assert_eq!(engine.user_dict_entries("きょう"), vec!["強".to_string()]);

        let converted = engine.convert("きょう", "");
        assert_eq!(converted[0], "強");
        assert_eq!(engine.candidates_for("きょう")[0], "強");

        let segments = engine.segments("きょう", "");
        assert_eq!(segments[0].candidates[0], "強");
        assert!(!segments[0].ambiguous, "user entries are never ambiguous");

        // Persisted: a second engine on the same data directory sees the entry.
        let again = open_engine(Some(&fixture.assets), Some(&fixture.data)).unwrap();
        assert_eq!(again.user_dict_len(), 1);
        assert_eq!(
            again.user_dict_all_entries(),
            vec![("きょう".to_string(), "強".to_string())]
        );

        assert!(again.remove_user_entry("きょう", "強").unwrap());
        assert_eq!(again.user_dict_len(), 0);
        assert!(again.add_user_entry("あ", "亜").is_ok());
        assert_eq!(again.import_user_dict_tsv("い\t胃\n").unwrap(), 1);
        again.clear_user_dict().unwrap();
        assert_eq!(again.user_dict_len(), 0);
    }

    #[test]
    fn learn_without_scorer_is_a_noop() {
        let fixture = fixture();
        let engine = engine(&fixture);
        engine.learn("", "きょう", &["今日".to_string()], 0);
        assert_eq!(engine.online_update_count(), 0);
        engine.learn("", "", &[], 0);
        assert_eq!(engine.online_update_count(), 0);
        assert!(engine.reset_online_learning().is_ok());
    }

    #[test]
    fn concurrent_user_dictionary_writes_stay_consistent() {
        let fixture = fixture();
        let engine = std::sync::Arc::new(engine(&fixture));
        let threads = 8;
        let per_thread = 25;

        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let engine = std::sync::Arc::clone(&engine);
                std::thread::spawn(move || {
                    for i in 0..per_thread {
                        engine
                            .add_user_entry(&format!("よみ{t}_{i}"), &format!("表記{t}_{i}"))
                            .expect("add_user_entry");
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("worker thread");
        }

        // Every mutation was persisted under one lock: the in-memory map and the TSV file must
        // both hold all entries, with no stale snapshot overwriting a concurrent write.
        let expected = (threads * per_thread) as usize;
        assert_eq!(engine.user_dict_len(), expected);
        let reloaded = UserDictionary::open(engine.data_dir().join("user_dict.tsv")).unwrap();
        assert_eq!(reloaded.len(), expected);
        assert_eq!(reloaded.all_entries().len(), expected);
    }

    #[test]
    fn readings_longer_than_the_scorer_window_still_convert() {
        let fixture = fixture();
        let engine = engine(&fixture);
        // 60 characters: longer than the scorer's MAX_READ window, so the tail spans have no
        // `logP` and must fall back to `WORST_LOGPROB` instead of panicking or producing empty
        // output.
        let reading = "きょうは".repeat(15);
        assert_eq!(reading.chars().count(), 60);
        let converted = engine.convert(&reading, "");
        assert!(!converted.is_empty());
        // Kanji surfaces are shorter than their readings, so only non-emptiness is asserted.
        assert!(!converted[0].is_empty());
        assert!(converted[0].contains('今'), "got {:?}", converted[0]);

        let segments = engine.segments(&reading, "");
        assert!(!segments.is_empty());
        assert_eq!(segments.last().unwrap().end, 60);
        for segment in &segments {
            assert!(segment.start < segment.end);
            assert!(!segment.candidates.is_empty());
        }
    }

    #[test]
    fn missing_assets_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(NayutaEngine::open(EngineConfig::with_paths(
            dir.path().join("nope"),
            dir.path()
        ))
        .is_err());
        assert!(open_engine(Some(&dir.path().join("nope")), None).is_err());
    }
}
