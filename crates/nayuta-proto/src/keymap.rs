//! User-customisable IME mode-switch keymap.
//!
//! Lives in `nayuta-proto` because every frontend (Windows TSF, fcitx5, ibus) and the settings GUI
//! must agree on one schema. It is deliberately OS-independent: frontends normalise their own key
//! codes to [`KeyName`] + [`Modifiers`] before asking, so the whole rule set is unit-tested on
//! Linux even though the TSF DLL only runs on Windows.
//!
//! Scope is the *mode switch only* — Japanese input ON/OFF and かな/英数 direction. Conversion
//! operations (Space, F6–F10, 無変換) stay in the daemon session, where `docs/ENGINE_SPEC.md`
//! defines them; duplicating them here would give them two owners.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::types::Modifiers;

/// A physical key, normalised from the platform key code.
///
/// The named variants exist because a single logical key can report as several platform codes:
/// the JIS 半角/全角 key arrives as `VK_KANJI`, `VK_OEM_AUTO` or `VK_OEM_ENLW` depending on the
/// keyboard driver. Frontends map all of them to [`KeyName::ZenkakuHankaku`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyName {
    /// Printable character as produced by the layout (`'a'`, `'A'`, `` '`' ``, `'。'`).
    Char(char),
    Space,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    /// JIS 半角/全角 (also `Alt` + `` ` `` on US layouts).
    ZenkakuHankaku,
    /// JIS 英数.
    Eisu,
    /// JIS かな / カタカナ・ひらがな.
    Kana,
    /// JIS 無変換.
    Muhenkan,
    /// JIS 変換.
    Henkan,
}

impl KeyName {
    /// Logical name of a protocol [`KeyCode`], or `None` for keys that never start a chord.
    ///
    /// Frontends normalise their own key codes to [`crate::KeyCode`] already, so keeping this
    /// mapping here means IBus and fcitx5 cannot drift apart on which key is 半角/全角.
    pub fn from_key_code(code: &crate::KeyCode) -> Option<Self> {
        Some(match code {
            crate::KeyCode::Char(c) => KeyName::Char(*c),
            crate::KeyCode::Space => KeyName::Space,
            crate::KeyCode::Enter => KeyName::Enter,
            crate::KeyCode::Escape => KeyName::Escape,
            crate::KeyCode::Tab => KeyName::Tab,
            crate::KeyCode::Backspace => KeyName::Backspace,
            crate::KeyCode::Delete => KeyName::Delete,
            // `KeyCode` has no dedicated 半角/全角 variant; on JIS that key reports itself as
            // ひらがな/カタカナ, so that is the name it gets.
            crate::KeyCode::HiraganaKatakana => KeyName::ZenkakuHankaku,
            crate::KeyCode::Eisu => KeyName::Eisu,
            crate::KeyCode::Muhenkan => KeyName::Muhenkan,
            crate::KeyCode::Henkan => KeyName::Henkan,
            _ => return None,
        })
    }
}

/// One key plus the modifiers that must be held for it to match.
///
/// `Shift` is intentionally *not* part of a chord: the produced [`KeyName::Char`] already carries
/// the shifted character, so `Shift + A` never matches a binding for `'a'` and shifted typing is
/// never swallowed by accident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Chord {
    pub key: KeyName,
    pub mods: Modifiers,
}

impl Chord {
    /// A chord with no command modifiers (the usual case for JIS mode keys).
    pub const fn plain(key: KeyName) -> Self {
        Chord {
            key,
            mods: Modifiers::none(),
        }
    }

    /// A chord with exactly `ctrl` held.
    pub const fn ctrl(key: KeyName) -> Self {
        Chord {
            key,
            mods: Modifiers {
                shift: false,
                ctrl: true,
                alt: false,
                super_key: false,
            },
        }
    }

    /// A chord with exactly `alt` held.
    pub const fn alt(key: KeyName) -> Self {
        Chord {
            key,
            mods: Modifiers {
                shift: false,
                ctrl: false,
                alt: true,
                super_key: false,
            },
        }
    }

    /// Whether `modifiers` match. `Shift` and the lock keys are ignored; see the type docs.
    fn matches(&self, key: KeyName, modifiers: Modifiers) -> bool {
        self.key == key
            && self.mods.ctrl == modifiers.ctrl
            && self.mods.alt == modifiers.alt
            && self.mods.super_key == modifiers.super_key
    }
}

impl fmt::Display for Chord {
    /// Compact label for the settings GUI and log lines (`ctrl+space`, `alt+` `, `zenkaku_hankaku`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::with_capacity(4);
        if self.mods.ctrl {
            parts.push("ctrl".to_string());
        }
        if self.mods.alt {
            parts.push("alt".to_string());
        }
        if self.mods.super_key {
            parts.push("super".to_string());
        }
        if self.mods.shift {
            parts.push("shift".to_string());
        }
        parts.push(match self.key {
            KeyName::Char(c) => c.to_string(),
            KeyName::Space => "space".to_string(),
            KeyName::Enter => "enter".to_string(),
            KeyName::Escape => "escape".to_string(),
            KeyName::Tab => "tab".to_string(),
            KeyName::Backspace => "backspace".to_string(),
            KeyName::Delete => "delete".to_string(),
            KeyName::ZenkakuHankaku => "zenkaku_hankaku".to_string(),
            KeyName::Eisu => "eisu".to_string(),
            KeyName::Kana => "kana".to_string(),
            KeyName::Muhenkan => "muhenkan".to_string(),
            KeyName::Henkan => "henkan".to_string(),
        });
        f.write_str(&parts.join("+"))
    }
}

impl fmt::Display for Action {
    /// The `config.toml` spelling.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Action::ToggleOpen => "toggle_open",
            Action::ToAlphanumeric => "to_alphanumeric",
            Action::ToHiragana => "to_hiragana",
            Action::ToHiraganaOnly => "to_hiragana_only",
        })
    }
}

/// What a mode key does to the Japanese input state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// 半角/全角: invert the keyboard open/close state.
    ToggleOpen,
    /// 英数: Japanese input OFF (the application receives plain Latin).
    ToAlphanumeric,
    /// かな: Japanese input ON.
    ToHiragana,
    /// かな while ON / 英数 while OFF, i.e. always ON. Reserved for a future かな key binding that
    /// should not close the IME; behaves like [`Action::ToHiragana`] today.
    ToHiraganaOnly,
}

/// One binding: the chord and what it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub chord: Chord,
    pub action: Action,
}

/// State the resolution may depend on.
///
/// `open`/`composing` are not used by the current actions but are part of the signature so a
/// future action (e.g. "toggle only while composing") does not change every call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ctx {
    /// Keyboard open/close state (Japanese input ON).
    pub open: bool,
    /// Whether a composition is live.
    pub composing: bool,
}

/// Result of asking the keymap about one key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// The text service owns this key and must not forward it to the application.
    Consume(Action),
    /// Not a mode key: hand it to the normal key routing.
    Pass,
}

/// The mode-switch bindings, in priority order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keymap {
    /// Bindings are matched in order; the first match wins, so a user binding placed first
    /// overrides a default one.
    pub bindings: Vec<Binding>,
}

impl Default for Keymap {
    /// The defaults reproduce the previously hard-coded Windows behaviour exactly, except that
    /// `Ctrl + Space` is *not* bound: it collides with application shortcuts (IDE completion,
    /// editor language toggles) and must be an opt-in binding.
    fn default() -> Self {
        Keymap {
            bindings: vec![
                Binding {
                    chord: Chord::plain(KeyName::ZenkakuHankaku),
                    action: Action::ToggleOpen,
                },
                // US keyboards have no 半角/全角 key; `Alt` + `` ` `` is the conventional stand-in
                // (and what MS-IME exposes on non-JIS hardware).
                Binding {
                    chord: Chord::alt(KeyName::Char('`')),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::plain(KeyName::Eisu),
                    action: Action::ToAlphanumeric,
                },
                Binding {
                    chord: Chord::plain(KeyName::Kana),
                    action: Action::ToHiragana,
                },
            ],
        }
    }
}

impl Keymap {
    /// Resolves one key press.
    ///
    /// Bindings are consulted **before** the "command shortcuts belong to the application" rule,
    /// so a user binding such as `Ctrl + Space` can actually claim the key. The guard against
    /// swallowing `Ctrl + C` is not a blanket `has_command()` check but the fact that no default
    /// binding names a letter with `Ctrl`; [`Keymap::conflicts`] reports bindings that would.
    pub fn resolve(&self, key: KeyName, modifiers: Modifiers, _ctx: Ctx) -> Resolution {
        match self.lookup(key, modifiers) {
            Some(action) => Resolution::Consume(action),
            None => Resolution::Pass,
        }
    }

    /// The action bound to this key press, if any.
    pub fn lookup(&self, key: KeyName, modifiers: Modifiers) -> Option<Action> {
        self.bindings
            .iter()
            .find(|binding| binding.chord.matches(key, modifiers))
            .map(|binding| binding.action)
    }

    /// Bindings that would take a key a text editor or application shortcut needs.
    ///
    /// Returns the offending chords so the settings GUI and `NayutaConfig::sanitized` can warn
    /// instead of silently breaking `Ctrl + C` / `Ctrl + Z`.
    pub fn conflicts(&self) -> Vec<Chord> {
        self.bindings
            .iter()
            .filter(|binding| is_reserved(binding.chord))
            .map(|binding| binding.chord)
            .collect()
    }

    /// This keymap with unsafe and duplicate bindings removed, capped at `max_bindings`.
    ///
    /// Used by `NayutaConfig::sanitized`, which runs on every load and every `SetConfig`, so it
    /// must be cheap and total: it cannot fail and always returns a usable keymap. Falling back to
    /// [`Keymap::default`] when everything is dropped is deliberate — an empty keymap would make
    /// Japanese input unreachable from the keyboard.
    pub fn repair(mut self, max_bindings: usize) -> Self {
        let mut seen: Vec<Chord> = Vec::with_capacity(self.bindings.len().min(max_bindings));
        self.bindings.retain(|binding| {
            if seen.len() >= max_bindings || is_reserved(binding.chord) {
                return false;
            }
            // First match wins, so a later duplicate could never fire anyway.
            if seen.contains(&binding.chord) {
                return false;
            }
            seen.push(binding.chord);
            true
        });
        if self.bindings.is_empty() {
            return Keymap::default();
        }
        self
    }
}

/// Whether this chord is one a text service must not claim.
///
/// `Ctrl`/`Super` combinations with a printable character are editing shortcuts (`Ctrl+C`,
/// `Ctrl+Z`, `Ctrl+W` kills the window); plain typing keys with no modifier would make the IME eat
/// ordinary input. Named mode keys are always allowed, as are `Alt` chords outside the reserved
/// Windows menu keys.
fn is_reserved(chord: Chord) -> bool {
    match chord.key {
        KeyName::Char(c) => {
            if chord.mods.ctrl || chord.mods.super_key {
                // Copy/paste/undo family and other editor shortcuts.
                c.is_ascii_alphanumeric()
            } else if chord.mods.alt {
                // Alt+letter / Alt+digit: menu accelerators in many applications.
                c.is_ascii_alphanumeric()
            } else {
                // A bare printable key must never be a mode key.
                true
            }
        }
        KeyName::Space => {
            // `Ctrl + Space` is the classic IME toggle and the most likely user binding, so it is
            // allowed; a bare Space must never be a mode key.
            chord.mods.is_none()
        }
        KeyName::Enter | KeyName::Tab | KeyName::Backspace | KeyName::Delete | KeyName::Escape => {
            !(chord.mods.alt || chord.mods.super_key)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MAX_KEYMAP_BINDINGS;

    fn ctx() -> Ctx {
        Ctx {
            open: true,
            composing: false,
        }
    }

    #[test]
    fn defaults_reproduce_the_previous_hard_coded_behaviour() {
        let keymap = Keymap::default();
        let none = Modifiers::none();
        assert_eq!(
            keymap.resolve(KeyName::ZenkakuHankaku, none, ctx()),
            Resolution::Consume(Action::ToggleOpen)
        );
        assert_eq!(
            keymap.resolve(KeyName::Eisu, none, ctx()),
            Resolution::Consume(Action::ToAlphanumeric)
        );
        assert_eq!(
            keymap.resolve(KeyName::Kana, none, ctx()),
            Resolution::Consume(Action::ToHiragana)
        );
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        assert_eq!(
            keymap.resolve(KeyName::Char('`'), alt, ctx()),
            Resolution::Consume(Action::ToggleOpen)
        );
    }

    #[test]
    fn ctrl_space_is_not_bound_by_default() {
        let keymap = Keymap::default();
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        assert_eq!(
            keymap.resolve(KeyName::Space, ctrl, ctx()),
            Resolution::Pass
        );
        // Plain space, Ctrl+C and a bare letter are not mode keys either.
        assert_eq!(
            keymap.resolve(KeyName::Space, Modifiers::none(), ctx()),
            Resolution::Pass
        );
        assert_eq!(
            keymap.resolve(
                KeyName::Char('c'),
                Modifiers {
                    ctrl: true,
                    ..Modifiers::none()
                },
                ctx()
            ),
            Resolution::Pass
        );
        assert_eq!(
            keymap.resolve(KeyName::Char('a'), Modifiers::none(), ctx()),
            Resolution::Pass
        );
    }

    #[test]
    fn a_user_binding_can_claim_ctrl_space() {
        // The whole point of moving the decision here: bindings are consulted before the
        // "command modifiers belong to the application" rule.
        let keymap = Keymap {
            bindings: vec![
                Binding {
                    chord: Chord::ctrl(KeyName::Space),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::plain(KeyName::ZenkakuHankaku),
                    action: Action::ToggleOpen,
                },
            ],
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        assert_eq!(
            keymap.resolve(KeyName::Space, ctrl, ctx()),
            Resolution::Consume(Action::ToggleOpen)
        );
        // Still exact: Ctrl+Space must not fire for plain Space.
        assert_eq!(
            keymap.resolve(KeyName::Space, Modifiers::none(), ctx()),
            Resolution::Pass
        );
        // And another Ctrl chord stays free.
        assert_eq!(
            keymap.resolve(
                KeyName::Char('c'),
                Modifiers {
                    ctrl: true,
                    ..Modifiers::none()
                },
                ctx()
            ),
            Resolution::Pass
        );
    }

    #[test]
    fn shift_does_not_affect_matching() {
        let keymap = Keymap::default();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::none()
        };
        assert_eq!(
            keymap.resolve(KeyName::ZenkakuHankaku, shift, ctx()),
            Resolution::Consume(Action::ToggleOpen)
        );
        // A shifted letter is a different KeyName, so it never matches a plain-letter binding.
        let odd = Keymap {
            bindings: vec![Binding {
                chord: Chord::plain(KeyName::Char('a')),
                action: Action::ToAlphanumeric,
            }],
        };
        assert_eq!(
            odd.resolve(KeyName::Char('A'), shift, ctx()),
            Resolution::Pass
        );
    }

    #[test]
    fn first_matching_binding_wins() {
        let keymap = Keymap {
            bindings: vec![
                Binding {
                    chord: Chord::plain(KeyName::ZenkakuHankaku),
                    action: Action::ToAlphanumeric,
                },
                Binding {
                    chord: Chord::plain(KeyName::ZenkakuHankaku),
                    action: Action::ToggleOpen,
                },
            ],
        };
        assert_eq!(
            keymap.resolve(KeyName::ZenkakuHankaku, Modifiers::none(), ctx()),
            Resolution::Consume(Action::ToAlphanumeric)
        );
    }

    #[test]
    fn conflicts_flag_editing_shortcuts_and_bare_keys() {
        let keymap = Keymap {
            bindings: vec![
                Binding {
                    chord: Chord::ctrl(KeyName::Char('c')),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::plain(KeyName::Char('a')),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::ctrl(KeyName::Space),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::plain(KeyName::ZenkakuHankaku),
                    action: Action::ToggleOpen,
                },
            ],
        };
        let conflicts = keymap.conflicts();
        assert_eq!(conflicts.len(), 2, "got {conflicts:?}");
        assert!(conflicts.contains(&Chord::ctrl(KeyName::Char('c'))));
        assert!(conflicts.contains(&Chord::plain(KeyName::Char('a'))));
        // The default keymap has no conflicts.
        assert!(Keymap::default().conflicts().is_empty());
    }

    #[test]
    fn repair_drops_conflicts_and_duplicates_and_keeps_order() {
        let keymap = Keymap {
            bindings: vec![
                Binding {
                    chord: Chord::ctrl(KeyName::Space),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::ctrl(KeyName::Char('c')),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::ctrl(KeyName::Space),
                    action: Action::ToAlphanumeric,
                },
                Binding {
                    chord: Chord::plain(KeyName::Eisu),
                    action: Action::ToAlphanumeric,
                },
            ],
        };
        let repaired = keymap.repair(MAX_KEYMAP_BINDINGS);
        assert_eq!(repaired.bindings.len(), 2, "got {:?}", repaired.bindings);
        // The surviving ctrl+space is the first occurrence, not the later duplicate.
        assert_eq!(repaired.bindings[0].action, Action::ToggleOpen);
        assert_eq!(repaired.bindings[1].chord.key, KeyName::Eisu);
    }

    #[test]
    fn repair_caps_the_binding_count() {
        // All of these are allowed chords (named mode keys, and Space with a command modifier),
        // so only the cap can drop them.
        let supers = Modifiers {
            super_key: true,
            ..Modifiers::none()
        };
        let bindings = vec![
            Chord::plain(KeyName::ZenkakuHankaku),
            Chord::plain(KeyName::Eisu),
            Chord::plain(KeyName::Kana),
            Chord::plain(KeyName::Muhenkan),
            Chord::plain(KeyName::Henkan),
            Chord::ctrl(KeyName::Space),
            Chord::alt(KeyName::Space),
            Chord {
                key: KeyName::Space,
                mods: supers,
            },
        ]
        .into_iter()
        .map(|chord| Binding {
            chord,
            action: Action::ToggleOpen,
        })
        .collect();
        let repaired = Keymap { bindings }.repair(4);
        assert_eq!(repaired.bindings.len(), 4);
        // The cap truncates rather than reorders: the first four survive in order.
        assert_eq!(repaired.bindings[0].chord.key, KeyName::ZenkakuHankaku);
        assert_eq!(repaired.bindings[3].chord.key, KeyName::Muhenkan);
    }

    #[test]
    fn repair_never_returns_an_empty_keymap() {
        let only_conflicts = Keymap {
            bindings: vec![Binding {
                chord: Chord::ctrl(KeyName::Char('c')),
                action: Action::ToggleOpen,
            }],
        };
        assert_eq!(
            only_conflicts.repair(MAX_KEYMAP_BINDINGS),
            Keymap::default(),
            "an empty keymap would make Japanese input unreachable"
        );
        let empty = Keymap {
            bindings: Vec::new(),
        };
        assert_eq!(empty.repair(MAX_KEYMAP_BINDINGS), Keymap::default());
    }

    #[test]
    fn chord_and_action_have_stable_display_forms() {
        assert_eq!(Chord::ctrl(KeyName::Space).to_string(), "ctrl+space");
        assert_eq!(Chord::alt(KeyName::Char('`')).to_string(), "alt+`");
        assert_eq!(
            Chord::plain(KeyName::ZenkakuHankaku).to_string(),
            "zenkaku_hankaku"
        );
        assert_eq!(Action::ToggleOpen.to_string(), "toggle_open");
        assert_eq!(Action::ToAlphanumeric.to_string(), "to_alphanumeric");
    }

    #[test]
    fn round_trips_through_serde() {
        let keymap = Keymap::default();
        // `postcard` is the dependency this crate already has; the wire/serde shape is what
        // matters, not the concrete format used by `config.toml`.
        let bytes = postcard::to_allocvec(&keymap).expect("serialize");
        let parsed: Keymap = postcard::from_bytes(&bytes).expect("deserialize");
        assert_eq!(parsed, keymap);
    }
}
