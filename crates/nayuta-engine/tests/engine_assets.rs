//! End-to-end checks against the real Nayuta assets.
//!
//! These run only when the repository `assets/` symlink (or `NAYUTA_ASSETS_DIR`) is present;
//! otherwise they are skipped so the suite still passes on a bare checkout.

use std::path::PathBuf;

use nayuta_engine::{Converter, EngineConfig, NayutaEngine};

fn assets_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("NAYUTA_ASSETS_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    for relative in ["assets", "../assets", "../../assets"] {
        candidates.push(PathBuf::from(relative));
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("dict/lexicon.ndict").is_file())
}

fn engine() -> Option<(NayutaEngine, tempfile::TempDir)> {
    let assets = assets_dir()?;
    let data = tempfile::tempdir().unwrap();
    let engine = NayutaEngine::open(EngineConfig {
        assets_dir: Some(assets),
        data_dir: Some(data.path().to_path_buf()),
        online_learning_enabled: Some(true),
        ..EngineConfig::default()
    })
    .expect("engine opens with real assets");
    Some((engine, data))
}

#[test]
fn converts_known_readings_with_the_scorer() {
    let Some((engine, _data)) = engine() else {
        eprintln!("skipping: assets not available");
        return;
    };
    assert!(engine.has_scorer(), "scorer.onnx should load");

    let converted = engine.convert("きょうはいいてんき", "");
    assert_eq!(converted.first().map(String::as_str), Some("今日はいい天気"));

    let converted = engine.convert("にほんごのへんかん", "");
    assert_eq!(converted.first().map(String::as_str), Some("日本語の変換"));

    // Katakana loanword: the english lexicon provides the latin surface.
    let converted = engine.convert("あんどろいど", "");
    assert_eq!(converted.first().map(String::as_str), Some("アンドロイド"));
    assert!(engine
        .candidates_for("あんどろいど")
        .contains(&"Android".to_string()));
}

#[test]
fn long_readings_stay_scorable_with_the_real_model() {
    let Some((engine, _data)) = engine() else {
        eprintln!("skipping: assets not available");
        return;
    };
    // Longer than the scorer's 48-character window: the tail spans must be left unscored
    // (WORST_LOGPROB fallback) rather than being sent to ONNX with out-of-range positions.
    // "きょうはいいてんき" is 9 characters.
    let reading = "きょうはいいてんき".repeat(4);
    assert_eq!(reading.chars().count(), 36);
    let longer = "きょうはいいてんき".repeat(5);
    assert_eq!(longer.chars().count(), 45);

    for candidate in [reading, longer] {
        let converted = engine.convert(&candidate, "");
        assert!(!converted.is_empty(), "no candidates for {candidate}");
        assert!(!converted[0].is_empty());
    }

    // 63 characters: spans past the window are dropped from the scoring request.
    let longest = "きょうはいいてんき".repeat(7);
    assert!(longest.chars().count() > 48);
    let converted = engine.convert(&longest, "");
    assert!(!converted.is_empty());
    let segments = engine.segments(&longest, "");
    assert!(!segments.is_empty());
    assert_eq!(
        segments.last().unwrap().end,
        longest.chars().count(),
        "segments must still cover the whole reading"
    );
}

#[test]
fn segments_and_candidates_are_consistent() {
    let Some((engine, _data)) = engine() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let segments = engine.segments("きょうはいいてんき", "");
    assert!(!segments.is_empty());
    assert_eq!(segments[0].candidates[0], "今日");
    let joined: String = segments.iter().map(|s| s.candidates[0].clone()).collect();
    assert_eq!(joined, "今日はいい天気");
    for segment in &segments {
        assert!(segment.start < segment.end);
    }

    let candidates = engine.candidates_for("きょう");
    assert_eq!(candidates.first().map(String::as_str), Some("今日"));
    assert!(candidates.len() > 1);
}

#[test]
fn user_dictionary_and_online_learning_round_trip() {
    let Some((engine, data)) = engine() else {
        eprintln!("skipping: assets not available");
        return;
    };

    // User dictionary: registered surfaces win immediately.
    assert!(engine.add_user_entry("あんどろいど", "アンドロイドOS").unwrap());
    assert_eq!(
        engine.convert("あんどろいど", "").first().map(String::as_str),
        Some("アンドロイドOS")
    );
    assert_eq!(engine.user_dict_len(), 1);

    // Online learning: one confirmed candidate updates and persists the weights.
    // (`learn` ignores lists longer than MAX_CANDIDATES, like the Android implementation.)
    let candidates = vec!["今日".to_string(), "京".to_string()];
    assert_eq!(engine.online_update_count(), 0);
    engine.learn("", "きょう", &candidates, 0);
    assert_eq!(engine.online_update_count(), 1);

    let state = data.path().join("online_learner.json");
    assert!(state.is_file(), "online learner state should be persisted");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(json["type"], "nayuta-online-learner");
    assert_eq!(json["version"], 1);
    assert_eq!(json["hidden"], 384);
    assert_eq!(json["updateCount"], 1);
    let weights = json["w"].as_array().unwrap();
    assert_eq!(weights.len(), 384);
    assert!(weights.iter().any(|w| w.as_f64().unwrap() != 0.0));

    // A fresh engine on the same data directory sees the update.
    let reopened = NayutaEngine::open(EngineConfig {
        assets_dir: Some(engine.assets_dir().to_path_buf()),
        data_dir: Some(data.path().to_path_buf()),
        ..EngineConfig::default()
    })
    .unwrap();
    assert_eq!(reopened.online_update_count(), 1);
    assert_eq!(reopened.user_dict_len(), 1);
}
