//! Online learning of the thin scoring layer, compatible with Android's exported JSON.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Result};

/// Learning rate.
pub const LR: f32 = 3.0;
/// L2 regularization.
pub const WEIGHT_DECAY: f32 = 1e-4;
/// Absolute weight clip.
pub const MAX_ABS: f32 = 5.0;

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
}

/// SGD-updated thin layer on top of the frozen BERT scorer.
pub struct OnlineLearner {
    path: Option<PathBuf>,
    hidden: usize,
    w: Vec<f32>,
    update_count: u64,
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
        }
    }

    /// Loads `online_learner.json` from `path`, returning a zero-initialized learner when the
    /// file is missing, unreadable, or incompatible.
    pub fn load(path: impl AsRef<Path>, hidden: usize) -> Self {
        let path = path.as_ref().to_path_buf();
        let mut learner = OnlineLearner::new(hidden, Some(path.clone()));
        let Ok(text) = std::fs::read_to_string(&path) else {
            return learner;
        };
        if learner.import_json(&text) {
            return learner;
        }
        tracing::warn!(
            "ignoring incompatible online learner state at {}",
            path.display()
        );
        learner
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
        }
    }

    /// Pretty JSON, identical in shape to the Android export.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_state()).unwrap_or_else(|_| "{}".to_string())
    }

    /// Imports an Android-exported JSON document.
    ///
    /// Returns `false` (leaving the state untouched) for a wrong `type`, a `hidden` mismatch or
    /// malformed JSON.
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
        true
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
        assert!((learner.w()[0] + 1.8).abs() < 1e-5);
        assert!((learner.w()[3] + 1.8).abs() < 1e-5);
    }

    #[test]
    fn weights_are_clipped() {
        let mut learner = OnlineLearner::new(2, None);
        let huge = vec![vec![100.0_f32, -100.0]];
        learner.update(&huge, &[0.0], 0).unwrap();
        // grad = -phi for prob 0 / chosen 0, so w = +300 / -300 before clipping.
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
        // grad = [-1, 1] → w = [3, -3]
        assert!((loaded.w()[0] - 3.0).abs() < 1e-6);
        assert!((loaded.w()[1] + 3.0).abs() < 1e-6);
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
    fn missing_file_yields_zero_weights() {
        let dir = tempfile::tempdir().unwrap();
        let learner = OnlineLearner::load(dir.path().join("absent.json"), 4);
        assert_eq!(learner.hidden(), 4);
        assert!(learner.w().iter().all(|w| *w == 0.0));
    }
}
