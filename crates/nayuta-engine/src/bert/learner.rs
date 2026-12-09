//! Online learning of the thin scoring layer, compatible with Android's exported JSON.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Result};

/// Learning rate (Android v0.2.23 lowered this from 3.0 to stop runaway drift).
pub const LR: f32 = 0.1;
/// L2 regularization (raised from 1e-4 in Android v0.2.23).
pub const WEIGHT_DECAY: f32 = 1e-3;
/// Absolute weight clip (lowered from 5.0 in Android v0.2.23).
pub const MAX_ABS: f32 = 1.0;
/// Algorithm generation; weights saved by an older generation are dropped on load.
pub const ALGO_VERSION: u32 = 2;

/// Serialized form of the learner (identical to the Android export).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnlineLearnerState {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub hidden: usize,
    #[serde(rename = "updateCount")]
    pub update_count: u64,
    pub w: Vec<f32>,
    /// Generation of the update rule that produced `w` (0 for pre-v0.2.23 exports).
    #[serde(rename = "algoVersion", default)]
    pub algo_version: u32,
    /// `scorer.onnx` generation the weights were learned against.
    #[serde(rename = "modelSignature", default)]
    pub model_signature: Option<String>,
}

/// SGD-updated thin layer on top of the frozen BERT scorer.
pub struct OnlineLearner {
    path: Option<PathBuf>,
    hidden: usize,
    w: Vec<f32>,
    update_count: u64,
    algo_version: u32,
    model_signature: Option<String>,
}

impl fmt::Debug for OnlineLearner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnlineLearner")
            .field("path", &self.path)
            .field("hidden", &self.hidden)
            .field("update_count", &self.update_count)
            .finish()
    }
}

impl OnlineLearner {
    /// Creates a zero-initialized learner that persists to `path` (if given).
    pub fn new(hidden: usize, path: Option<PathBuf>) -> Self {
        OnlineLearner {
            path,
            hidden,
            w: vec![0.0; hidden],
            update_count: 0,
            algo_version: ALGO_VERSION,
            model_signature: None,
        }
    }

    /// Loads `online_learner.json` from `path`, returning a zero-initialized learner when the
    /// file is missing, unreadable, or incompatible.
    ///
    /// State written by an older update-rule generation (`algoVersion` below
    /// [`ALGO_VERSION`]) is discarded and re-persisted empty, mirroring Android v0.2.23: the
    /// pre-0.1 learning rate produced weights that skewed the scorer permanently.
    pub fn load(path: impl AsRef<Path>, hidden: usize) -> Self {
        let path = path.as_ref().to_path_buf();
        let mut learner = OnlineLearner::new(hidden, Some(path.clone()));
        let Ok(text) = std::fs::read_to_string(&path) else {
            return learner;
        };
        if !learner.import_json(&text) {
            tracing::warn!(
                "ignoring incompatible online learner state at {}",
                path.display()
            );
            return learner;
        }
        if learner.algo_version != ALGO_VERSION {
            tracing::info!(
                "dropping online learner weights from algorithm generation {}",
                learner.algo_version
            );
            learner.w.iter_mut().for_each(|v| *v = 0.0);
            learner.update_count = 0;
            learner.algo_version = ALGO_VERSION;
            if let Err(e) = learner.save() {
                tracing::warn!("failed to persist the reset online learner state: {e}");
            }
        }
        learner
    }

    /// Compares the loaded weights against the `scorer.onnx` generation in use and clears them
    /// when the model changed, so features learned in the old embedding space cannot skew the new
    /// scores. Mirrors Android's `OnlineLearner.syncModelSignature`.
    pub fn sync_model_signature(&mut self, signature: &str) -> Result<()> {
        if signature.is_empty() {
            return Ok(());
        }
        if self.model_signature.as_deref() == Some(signature) {
            return Ok(());
        }
        let stale =
            self.model_signature.is_some() && (self.update_count > 0 || self.w.iter().any(|v| *v != 0.0));
        if stale {
            tracing::info!("scorer model changed; resetting online learner weights");
            self.w.iter_mut().for_each(|v| *v = 0.0);
            self.update_count = 0;
        }
        self.model_signature = Some(signature.to_string());
        self.algo_version = ALGO_VERSION;
        self.save()
    }

    /// Weight vector.
    pub fn w(&self) -> &[f32] {
        &self.w
    }

    /// Number of applied updates.
    pub fn update_count(&self) -> u64 {
        self.update_count
    }

    /// Feature dimension.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// Persistence path, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Applies one SGD step using `phi` (K × H features), the model probabilities and the
    /// index the user confirmed.
    pub fn update(&mut self, phi: &[Vec<f32>], probs: &[f32], chosen: usize) -> Result<()> {
        if phi.is_empty() || chosen >= phi.len() {
            return Ok(());
        }
        let mut grad = vec![0.0_f32; self.hidden];
        for (k, row) in phi.iter().enumerate() {
            let prob = probs.get(k).copied().unwrap_or(0.0);
            let coef = if k == chosen { prob - 1.0 } else { prob };
            if coef == 0.0 {
                continue;
            }
            for (d, value) in row.iter().take(self.hidden).enumerate() {
                grad[d] += coef * value;
            }
        }
        for (d, g) in grad.iter().enumerate() {
            let w = self.w[d] - LR * (*g + WEIGHT_DECAY * self.w[d]);
            self.w[d] = w.clamp(-MAX_ABS, MAX_ABS);
        }
        self.update_count += 1;
        self.save()
    }

    /// Serialized JSON state.
    pub fn to_state(&self) -> OnlineLearnerState {
        OnlineLearnerState {
            kind: "nayuta-online-learner".to_string(),
            version: 1,
            hidden: self.hidden,
            update_count: self.update_count,
            w: self.w.clone(),
            algo_version: self.algo_version,
            model_signature: self.model_signature.clone(),
        }
    }

    /// Pretty JSON, identical in shape to the Android export.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_state()).unwrap_or_else(|_| "{}".to_string())
    }

    /// Imports an Android-exported JSON document.
    ///
    /// Returns `false` (leaving the state untouched) for a wrong `type`, a `hidden` mismatch or
    /// malformed JSON. The stored generation tag is kept, so [`OnlineLearner::load`] still drops
    /// weights written by an older update rule; an explicit user import goes through
    /// [`OnlineLearner::mark_current_generation`] instead.
    pub fn import_json(&mut self, json: &str) -> bool {
        let Ok(state) = serde_json::from_str::<OnlineLearnerState>(json) else {
            return false;
        };
        if state.kind != "nayuta-online-learner" {
            return false;
        }
        if state.w.len() != self.hidden {
            return false;
        }
        if !state.w.iter().all(|v| v.is_finite()) {
            return false;
        }
        self.w = state.w;
        self.update_count = state.update_count;
        self.algo_version = state.algo_version;
        self.model_signature = state.model_signature;
        true
    }

    /// Stamps the loaded weights with the current update-rule generation.
    ///
    /// Used after an explicit user import so the restored state is not discarded on the next
    /// start, unlike weights that merely happen to be old.
    pub fn mark_current_generation(&mut self) {
        self.algo_version = ALGO_VERSION;
    }

    /// Writes the state atomically (temp file + rename) when a path is configured.
    pub fn save(&self) -> Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| EngineError::io(parent, e))?;
            }
        }
        let directory = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut temp = tempfile::Builder::new()
            .prefix(".online_learner")
            .suffix(".tmp")
            .tempfile_in(&directory)
            .map_err(|e| EngineError::io(&directory, e))?;
        temp.write_all(self.to_json().as_bytes())
            .map_err(|e| EngineError::io(temp.path(), e))?;
        temp.flush().map_err(|e| EngineError::io(temp.path(), e))?;
        temp.as_file()
            .sync_all()
            .map_err(|e| EngineError::io(temp.path(), e))?;
        temp.persist(&path)
            .map_err(|e| EngineError::io(&path, e.error))?;
        Ok(())
    }

    /// Clears the learned weights and persists the reset state.
    pub fn reset(&mut self) -> Result<()> {
        self.w.iter_mut().for_each(|v| *v = 0.0);
        self.update_count = 0;
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phi() -> Vec<Vec<f32>> {
        vec![vec![1.0, 0.0, -1.0, 0.5], vec![0.0, 1.0, 0.0, -0.5]]
    }

    #[test]
    fn sgd_moves_towards_chosen_candidate() {
        let mut learner = OnlineLearner::new(4, None);
        let features = phi();
        let probs = [0.6_f32, 0.4];
        let chosen = 1;
        learner.update(&features, &probs, chosen).unwrap();
        assert_eq!(learner.update_count(), 1);

        // grad[d] = sum_k ((k == chosen ? p - 1 : p) * phi[k][d]), computed independently.
        let mut grad = [0.0_f32; 4];
        for (k, row) in features.iter().enumerate() {
            let coef = if k == chosen { probs[k] - 1.0 } else { probs[k] };
            for (d, value) in row.iter().enumerate() {
                grad[d] += coef * value;
            }
        }
        for (d, expected_grad) in grad.iter().enumerate() {
            let expected = (-LR * (expected_grad + WEIGHT_DECAY * 0.0)).clamp(-MAX_ABS, MAX_ABS);
            assert!((learner.w()[d] - expected).abs() < 1e-6, "d={d}");
        }
        assert!(learner.w()[0] < 0.0);
        assert!(learner.w()[2] > 0.0);
        assert!((learner.w()[3] + LR * 0.6).abs() < 1e-6);
    }

    #[test]
    fn weights_are_clipped() {
        let mut learner = OnlineLearner::new(2, None);
        let huge = vec![vec![100.0_f32, -100.0]];
        learner.update(&huge, &[0.0], 0).unwrap();
        // grad = -phi for prob 0 / chosen 0, so w = +100 * LR / -100 * LR before clipping.
        assert!((learner.w()[0] - MAX_ABS).abs() < 1e-6);
        assert!((learner.w()[1] + MAX_ABS).abs() < 1e-6);
    }

    #[test]
    fn zero_coefficients_do_nothing() {
        let mut learner = OnlineLearner::new(4, None);
        let phi = vec![vec![1.0, 1.0, 1.0, 1.0]];
        // chosen = 0, prob = 1 → coef 0 → no gradient.
        learner.update(&phi, &[1.0], 0).unwrap();
        assert!(learner.w().iter().all(|w| *w == 0.0));
        // Out-of-range chosen / empty phi are ignored.
        learner.update(&phi, &[0.5], 5).unwrap();
        learner.update(&[], &[], 0).unwrap();
        assert!(learner.w().iter().all(|w| *w == 0.0));
    }

    #[test]
    fn json_round_trip_matches_android_format() {
        let mut learner = OnlineLearner::new(3, None);
        learner.w = vec![0.5, -0.25, 1.0];
        let json = learner.to_json();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["type"], "nayuta-online-learner");
        assert_eq!(value["version"], 1);
        assert_eq!(value["hidden"], 3);
        assert_eq!(value["updateCount"], 0);
        assert_eq!(value["w"][0], 0.5);

        let mut other = OnlineLearner::new(3, None);
        assert!(other.import_json(&json));
        assert_eq!(other.w(), &[0.5_f32, -0.25, 1.0]);
    }

    #[test]
    fn rejects_incompatible_json() {
        let mut learner = OnlineLearner::new(2, None);
        assert!(!learner.import_json("{}"));
        assert!(!learner.import_json(
            r#"{"type":"other","version":1,"hidden":2,"updateCount":0,"w":[1,2]}"#
        ));
        assert!(!learner.import_json(
            r#"{"type":"nayuta-online-learner","version":1,"hidden":3,"updateCount":0,"w":[1,2,3]}"#
        ));
        assert_eq!(learner.w(), &[0.0_f32, 0.0]);
    }

    #[test]
    fn saves_and_loads_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/online_learner.json");
        let mut learner = OnlineLearner::new(2, Some(path.clone()));
        learner.update(&[vec![1.0, -1.0]], &[0.0], 0).unwrap();
        assert!(path.exists());
        let loaded = OnlineLearner::load(&path, 2);
        assert_eq!(loaded.update_count(), 1);
        // grad = [-1, 1] → w = [LR, -LR]
        assert!((loaded.w()[0] - LR).abs() < 1e-6);
        assert!((loaded.w()[1] + LR).abs() < 1e-6);
        // No stray temp files are left behind.
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["online_learner.json".to_string()]);
    }

    #[test]
    fn reset_zeroes_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("online_learner.json");
        let mut learner = OnlineLearner::new(2, Some(path.clone()));
        learner.update(&[vec![1.0, 1.0]], &[0.0], 0).unwrap();
        learner.reset().unwrap();
        assert_eq!(learner.update_count(), 0);
        assert!(learner.w().iter().all(|w| *w == 0.0));
        let loaded = OnlineLearner::load(&path, 2);
        assert_eq!(loaded.update_count(), 0);
    }

    #[test]
    fn weights_from_an_older_generation_are_dropped_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("online_learner.json");
        // A pre-v0.2.23 state: no `algoVersion`, LR=3.0 weights.
        let legacy = r#"{"type":"nayuta-online-learner","version":1,"hidden":2,"updateCount":7,"w":[4.5,-4.5]}"#;
        std::fs::write(&path, legacy).unwrap();

        let learner = OnlineLearner::load(&path, 2);
        assert_eq!(learner.update_count(), 0);
        assert!(learner.w().iter().all(|w| *w == 0.0));
        // The reset is persisted, so the dropped weights never come back.
        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.contains("algoVersion"));
        assert!(!rewritten.contains("4.5"));

        // A current-generation state survives the load.
        let mut current = OnlineLearner::new(2, Some(path.clone()));
        current.update(&[vec![1.0, -1.0]], &[0.0], 0).unwrap();
        let reloaded = OnlineLearner::load(&path, 2);
        assert_eq!(reloaded.update_count(), 1);
        assert!((reloaded.w()[0] - LR).abs() < 1e-6);
    }

    #[test]
    fn changing_the_scorer_model_resets_the_learned_weights() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("online_learner.json");
        let mut learner = OnlineLearner::new(2, Some(path.clone()));
        learner.update(&[vec![1.0, 1.0]], &[0.0], 0).unwrap();
        assert_eq!(learner.update_count(), 1);

        // First signature: weights are attributed to this model, nothing is dropped.
        learner.sync_model_signature("scorer-100").unwrap();
        assert_eq!(learner.update_count(), 1);

        // Same model (e.g. after a restart): still kept.
        learner.sync_model_signature("scorer-100").unwrap();
        assert_eq!(learner.update_count(), 1);

        // Model swapped: weights learned in the old embedding space are discarded.
        learner.sync_model_signature("scorer-200").unwrap();
        assert_eq!(learner.update_count(), 0);
        assert!(learner.w().iter().all(|w| *w == 0.0));
        let reloaded = OnlineLearner::load(&path, 2);
        assert_eq!(reloaded.update_count(), 0);
    }

    #[test]
    fn missing_file_yields_zero_weights() {
        let dir = tempfile::tempdir().unwrap();
        let learner = OnlineLearner::load(dir.path().join("absent.json"), 4);
        assert_eq!(learner.hidden(), 4);
        assert!(learner.w().iter().all(|w| *w == 0.0));
    }
}
