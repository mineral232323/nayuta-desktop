//! Shared user configuration types (`config.toml` + IPC).
//!
//! Kept dependency-free (serde only) inside `nayuta-proto` so every crate — daemon, client,
//! session, CLI, and settings GUI — shares the exact same schema.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::exclusion::AppExclusions;
use crate::keymap::Keymap;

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

/// Maximum number of mode-switch bindings accepted from `config.toml`.
pub const MAX_KEYMAP_BINDINGS: usize = 32;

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
    ///
    /// Off by default since v0.2.23 parity: the online layer can drift the scorer away from the
    /// model's own judgement, so it is opt-in.
    pub online_learning: bool,
    /// Automatically focus the first ambiguous segment when entering conversion.
    pub ambiguous_focus: bool,
    /// Automatically show candidates for the first ambiguous segment after live conversion.
    pub live_ambiguous_candidates: bool,
    /// Automatically add manually selected segment candidates to the user dictionary on commit.
    pub auto_user_dict: bool,
    /// Include English surface suggestions from `dict/english.tsv` during conversion.
    pub english_conversion: bool,
    /// Enable the stage-2 surface refiner reranker (`model/surface_refiner.onnx`).
    pub surface_refiner: bool,
    /// Check GitHub Releases for newer versions when opening the settings app.
    pub auto_update_check: bool,
    /// Include GitHub pre-releases (e.g. `v0.1.x-pre`) when checking for updates.
    pub include_prereleases: bool,
    /// ONNX Runtime intra-op thread count per model session (applied on daemon restart).
    pub intra_threads: usize,
    /// Mode-switch keys (半角/全角, 英数, かな, …).
    ///
    /// An absent keymap table means [`Keymap::default()`]. `sanitized()` drops bindings that
    /// would steal an editing shortcut; [`NayutaConfig::keymap_conflicts`] reports them so the
    /// settings GUI can warn instead of silently discarding the user's choice.
    pub keymap: Keymap,
    /// Programs the IME leaves alone (games, remote desktops, editors with their own completion).
    ///
    /// See [`AppExclusions`]: a bare name matches the process name, a path is matched as a
    /// suffix, and `*` is the only wildcard.
    pub exclusions: AppExclusions,
}

impl Default for NayutaConfig {
    fn default() -> Self {
        NayutaConfig {
            live_conversion: true,
            live_conversion_ms: DEFAULT_LIVE_CONVERSION_MS,
            shift_latin: true,
            auto_english: AutoEnglishConfig::Auto,
            auto_return_to_japanese: true,
            online_learning: false,
            ambiguous_focus: true,
            live_ambiguous_candidates: false,
            auto_user_dict: true,
            english_conversion: true,
            surface_refiner: true,
            auto_update_check: true,
            include_prereleases: true,
            intra_threads: DEFAULT_INTRA_THREADS,
            keymap: Keymap::default(),
            exclusions: AppExclusions::default(),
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

    /// Clamps numeric fields to safe bounds, repairs the keymap, and tidies the exclusion list.
    ///
    /// The keymap is repaired rather than rejected because a bad binding fails silently: a config
    /// that bound `Ctrl + C` would simply stop copy from working in every application. Bindings
    /// that steal an editing shortcut or a bare printable key are dropped, duplicates keep the
    /// first occurrence (matching is first-match-wins), at most [`MAX_KEYMAP_BINDINGS`] survive,
    /// and a keymap left empty falls back to the defaults so nobody can lock themselves out of
    /// Japanese input.
    pub fn sanitized(mut self) -> Self {
        self.live_conversion_ms = self.live_conversion_ms.min(MAX_LIVE_CONVERSION_MS);
        self.intra_threads = self.intra_threads.clamp(1, MAX_INTRA_THREADS);
        self.keymap = self.keymap.repair(MAX_KEYMAP_BINDINGS);
        self.exclusions = self.exclusions.sanitized();
        self
    }

    /// Bindings in this config that a text service must not claim.
    ///
    /// Non-empty after loading a `config.toml` means the user wrote bindings that would have
    /// broken `Ctrl + C`-style shortcuts, so the settings GUI should say which ones were ignored.
    pub fn keymap_conflicts(&self) -> Vec<crate::keymap::Chord> {
        self.keymap.conflicts()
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
        PathBuf::from("nayuta-config.toml")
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
        PathBuf::from("nayuta-config.toml")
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{Action, Binding, Chord, KeyName};

    #[test]
    fn default_config_has_the_default_keymap() {
        assert_eq!(NayutaConfig::default().keymap, Keymap::default());
        assert!(NayutaConfig::default().keymap_conflicts().is_empty());
    }

    #[test]
    fn a_config_without_an_exclusions_table_has_none() {
        let parsed: NayutaConfig = toml::from_str("live_conversion = false\n").expect("parse");
        assert!(!parsed.exclusions.excludes("notepad.exe", None));
    }

    #[test]
    fn exclusions_survive_a_toml_round_trip_and_sanitize_on_load() {
        // `[exclusions] apps = [...]` in a hand-written file is the same thing, spelled out.
        let text = "exclusions.apps = [\" notepad.exe \", \"\", \"NOTEPAD.EXE\", \"*steam*\"]\n";
        let parsed: NayutaConfig = toml::from_str(text).expect("parse");
        // Not sanitized yet: what the file says is what the GUI shows before saving.
        assert_eq!(parsed.exclusions.apps.len(), 4);
        let sanitized = parsed.sanitized();
        assert_eq!(sanitized.exclusions.apps, vec!["notepad.exe", "*steam*"]);
        assert!(sanitized.exclusions.excludes("Notepad.EXE", None));
        assert!(!sanitized.exclusions.excludes("code.exe", None));
    }

    #[test]
    fn a_config_without_a_keymap_table_keeps_the_defaults() {
        // Backward compatibility: an existing config.toml has no `[keymap]` table and must keep
        // 半角/全角 etc. working, not silently fall back to an empty keymap.
        let parsed: NayutaConfig = toml::from_str("live_conversion = false\n").expect("parse");
        assert_eq!(parsed.keymap, Keymap::default());
    }

    #[test]
    fn a_ctrl_space_binding_survives_a_toml_round_trip() {
        let mut config = NayutaConfig::default();
        config.keymap.bindings.insert(
            0,
            Binding {
                chord: Chord::ctrl(KeyName::Space),
                action: Action::ToggleOpen,
            },
        );
        let text = toml::to_string(&config).expect("serialize");
        let parsed: NayutaConfig = toml::from_str(&text).expect("parse");
        assert_eq!(parsed.keymap, config.keymap);
        assert_eq!(
            parsed.keymap.lookup(KeyName::Space, crate::types::Modifiers {
                ctrl: true,
                ..crate::types::Modifiers::none()
            }),
            Some(Action::ToggleOpen)
        );
    }

    #[test]
    fn sanitized_drops_a_ctrl_c_binding_but_keeps_the_rest() {
        let text = r#"
[[keymap.bindings]]
action = "toggle_open"
[keymap.bindings.chord]
key = "space"
[keymap.bindings.chord.mods]
ctrl = true

[[keymap.bindings]]
action = "toggle_open"
[keymap.bindings.chord]
key = { char = "c" }
[keymap.bindings.chord.mods]
ctrl = true
"#;
        let raw: NayutaConfig = toml::from_str(text).expect("parse");
        assert_eq!(raw.keymap.bindings.len(), 2);
        assert_eq!(raw.keymap_conflicts().len(), 1);

        let clean = raw.clone().sanitized();
        assert_eq!(clean.keymap.bindings.len(), 1);
        assert_eq!(
            clean
                .keymap
                .lookup(KeyName::Space, crate::types::Modifiers {
                    ctrl: true,
                    ..crate::types::Modifiers::none()
                }),
            Some(Action::ToggleOpen)
        );
        // The offending binding is reported before it is dropped.
        assert_eq!(raw.keymap_conflicts()[0].key, KeyName::Char('c'));
    }

    #[test]
    fn sanitized_clamps_numeric_fields() {
        let config = NayutaConfig {
            live_conversion_ms: 999_999,
            intra_threads: 0,
            ..NayutaConfig::default()
        }
        .sanitized();
        assert_eq!(config.live_conversion_ms, MAX_LIVE_CONVERSION_MS);
        assert_eq!(config.intra_threads, 1);
    }

    #[test]
    fn ctrl_space_and_alt_space_survive_toml_pretty_round_trip() {
        // Mirrors `save_config_file`, which uses `toml::to_string_pretty` + `sanitized()`.
        let mut config = NayutaConfig::default();
        config.keymap.bindings.push(Binding {
            chord: Chord::ctrl(KeyName::Space),
            action: Action::ToggleOpen,
        });
        config.keymap.bindings.push(Binding {
            chord: Chord::alt(KeyName::Space),
            action: Action::ToHiragana,
        });
        let sanitized = config.sanitized();
        let toml_text = toml::to_string_pretty(&sanitized).expect("toml pretty");
        let reparsed = toml::from_str::<NayutaConfig>(&toml_text)
            .expect("toml parse")
            .sanitized();
        assert_eq!(reparsed.keymap, sanitized.keymap);
        assert_eq!(
            reparsed.keymap.lookup(
                KeyName::Space,
                crate::types::Modifiers {
                    ctrl: true,
                    ..crate::types::Modifiers::none()
                }
            ),
            Some(Action::ToggleOpen)
        );
        assert_eq!(
            reparsed.keymap.lookup(
                KeyName::Space,
                crate::types::Modifiers {
                    alt: true,
                    ..crate::types::Modifiers::none()
                }
            ),
            Some(Action::ToHiragana)
        );
    }

    #[test]
    fn ambiguous_candidate_settings_default_and_round_trip() {
        let defaults = NayutaConfig::default();
        assert!(defaults.ambiguous_focus);
        assert!(!defaults.live_ambiguous_candidates);
        assert!(defaults.auto_user_dict);
        assert!(defaults.english_conversion);
        assert!(defaults.surface_refiner);
        assert!(defaults.auto_update_check);
        assert!(defaults.include_prereleases);

        // Existing config.toml without these keys keeps the defaults.
        let legacy: NayutaConfig = toml::from_str("live_conversion = true\n").expect("parse");
        assert!(legacy.ambiguous_focus);
        assert!(!legacy.live_ambiguous_candidates);
        assert!(legacy.auto_user_dict);
        assert!(legacy.english_conversion);
        assert!(legacy.surface_refiner);
        assert!(legacy.auto_update_check);
        assert!(legacy.include_prereleases);

        let custom = NayutaConfig {
            ambiguous_focus: false,
            live_ambiguous_candidates: true,
            auto_user_dict: false,
            english_conversion: false,
            surface_refiner: false,
            auto_update_check: false,
            include_prereleases: false,
            ..NayutaConfig::default()
        };
        let toml_text = toml::to_string_pretty(&custom).expect("toml pretty");
        let reparsed: NayutaConfig = toml::from_str(&toml_text).expect("toml parse");
        assert!(!reparsed.ambiguous_focus);
        assert!(reparsed.live_ambiguous_candidates);
        assert!(!reparsed.auto_user_dict);
        assert!(!reparsed.english_conversion);
        assert!(!reparsed.surface_refiner);
        assert!(!reparsed.auto_update_check);
        assert!(!reparsed.include_prereleases);
    }
}
