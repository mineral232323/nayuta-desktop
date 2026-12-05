//! Shared user configuration types (`config.toml` + IPC).
//!
//! Kept dependency-free (serde only) inside `nayuta-proto` so every crate — daemon, client,
//! session, CLI, and settings GUI — shares the exact same schema.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Environment variable overriding the `config.toml` path.
pub const CONFIG_PATH_ENV: &str = "NAYUTA_CONFIG_PATH";

/// Default live-conversion delay in milliseconds.
pub const DEFAULT_LIVE_CONVERSION_MS: u32 = 500;

/// Default ONNX Runtime intra-op thread count.
pub const DEFAULT_INTRA_THREADS: usize = 2;

/// Maximum allowed live-conversion delay in milliseconds.
pub const MAX_LIVE_CONVERSION_MS: u32 = 5_000;

/// Maximum allowed ONNX intra-op thread count.
pub const MAX_INTRA_THREADS: usize = 32;

/// Behavior when typing lowercase English words during Japanese composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoEnglishConfig {
    /// Switch the preedit immediately into Latin mode on romaji break + word-list prefix match.
    #[default]
    Auto,
    /// Stay in Japanese composition and show matching English words in Space candidates.
    Candidates,
    /// Disable lowercase auto-English detection (`Shift + letter` is controlled separately).
    Off,
}

impl AutoEnglishConfig {
    /// Parses `"auto"`, `"candidates"`, or `"off"` (case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "1" | "true" | "on" => Some(AutoEnglishConfig::Auto),
            "candidates" | "candidate" | "cand" => Some(AutoEnglishConfig::Candidates),
            "off" | "0" | "false" | "none" => Some(AutoEnglishConfig::Off),
            _ => None,
        }
    }

    /// Canonical lowercase string form.
    pub const fn as_str(self) -> &'static str {
        match self {
            AutoEnglishConfig::Auto => "auto",
            AutoEnglishConfig::Candidates => "candidates",
            AutoEnglishConfig::Off => "off",
        }
    }
}

/// Persistent user configuration (`~/.config/nayuta/config.toml` on Linux/macOS,
/// `%APPDATA%\nayuta\config.toml` on Windows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NayutaConfig {
    /// Enable automatic live conversion after typing pauses.
    pub live_conversion: bool,
    /// Delay before live conversion triggers, in milliseconds.
    pub live_conversion_ms: u32,
    /// Enter temporary Latin input mode when pressing `Shift + letter`.
    pub shift_latin: bool,
    /// Lowercase auto-English behavior (`auto` | `candidates` | `off`).
    pub auto_english: AutoEnglishConfig,
    /// Automatically commit an auto-switched English word and return to Japanese when kana follows.
    pub auto_return_to_japanese: bool,
    /// Learn from candidate selections on commit.
    pub online_learning: bool,
    /// ONNX Runtime intra-op thread count per model session (applied on daemon restart).
    pub intra_threads: usize,
}

impl Default for NayutaConfig {
    fn default() -> Self {
        NayutaConfig {
            live_conversion: true,
            live_conversion_ms: DEFAULT_LIVE_CONVERSION_MS,
            shift_latin: true,
            auto_english: AutoEnglishConfig::Auto,
            auto_return_to_japanese: true,
            online_learning: true,
            intra_threads: DEFAULT_INTRA_THREADS,
        }
    }
}

impl NayutaConfig {
    /// Effective live-conversion timer delay (`0` when live conversion is disabled).
    pub const fn effective_live_delay_ms(&self) -> u32 {
        if self.live_conversion {
            self.live_conversion_ms
        } else {
            0
        }
    }

    /// Clamps numeric fields to safe bounds.
    pub fn sanitized(mut self) -> Self {
        self.live_conversion_ms = self.live_conversion_ms.min(MAX_LIVE_CONVERSION_MS);
        self.intra_threads = self.intra_threads.clamp(1, MAX_INTRA_THREADS);
        self
    }
}

/// Default path for `config.toml`, honoring `NAYUTA_CONFIG_PATH`.
pub fn default_config_path() -> PathBuf {
    if let Ok(path) = std::env::var(CONFIG_PATH_ENV) {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join("nayuta").join("config.toml");
            }
        }
        return PathBuf::from("nayuta-config.toml");
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("nayuta")
                    .join("config.toml");
            }
        }
        return PathBuf::from("nayuta-config.toml");
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("nayuta").join("config.toml");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("nayuta")
                    .join("config.toml");
            }
        }
        PathBuf::from("nayuta-config.toml")
    }
}
