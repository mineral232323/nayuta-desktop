//! Windows virtual-key (`VK_*`) translation to `nayuta_proto::KeyEvent`.
//!
//! Kept OS-independent so all key-routing and `OnTestKeyDown` decisions can be thoroughly
//! unit-tested on Linux as well as Windows.

use nayuta_proto::keymap::{Action, Ctx, KeyName, Keymap, Resolution};
use nayuta_proto::{KeyCode, KeyEvent, Modifiers};

// Standard Windows Virtual-Key constants (matches `Win32::UI::Input::KeyboardAndMouse`).
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_CONVERT: u16 = 0x1C;
pub const VK_NONCONVERT: u16 = 0x1D;
pub const VK_SPACE: u16 = 0x20;
pub const VK_PRIOR: u16 = 0x21; // PageUp
pub const VK_NEXT: u16 = 0x22; // PageDown
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_F6: u16 = 0x75;
pub const VK_F7: u16 = 0x76;
pub const VK_F8: u16 = 0x77;
pub const VK_F9: u16 = 0x78;
pub const VK_F10: u16 = 0x79;
pub const VK_KANJI: u16 = 0x19;
pub const VK_OEM_3: u16 = 0xC0; // ` / ~ on US keyboards, 半角/全角 on JIS keyboards
pub const VK_OEM_AUTO: u16 = 0xF3; // JIS 半角/全角
pub const VK_OEM_ENLW: u16 = 0xF4; // JIS 半角/全角
pub const VK_OEM_COPY: u16 = 0xF2; // JIS カタカナ/ひらがな
pub const VK_OEM_ATTN: u16 = 0xF0; // JIS 英数
pub const VK_KANA: u16 = 0x15; // JIS かな (Hiragana/Katakana key)

/// `TF_MOD_ALT` from Win32 `TextServices`, kept OS-independent so `keys` tests run on Linux.
pub const TF_MOD_ALT: u32 = 0x0001;
/// `TF_MOD_CONTROL` from Win32 `TextServices`.
pub const TF_MOD_CONTROL: u32 = 0x0002;

/// A Win32 virtual-key + `TF_MOD_*` specification for `ITfKeystrokeMgr::PreserveKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreservedKeySpec {
    pub vk: u16,
    pub tf_modifiers: u32,
    pub action: Action,
}

/// Command-modified mode-switch bindings that TSF should reserve via `PreserveKey`.
///
/// Unmodified JIS mode keys (`半角/全角`, `英数`, `かな`) already reach `OnTestKeyDown`, whereas
/// `Ctrl+Space` and other `Ctrl`/`Alt` chords are often claimed by host accelerators or editors
/// (VS Code, RichEdit, Chromium/WebView2) before `OnTestKeyDown` runs. `Win` (`super_key`) chords
/// are omitted because `TF_PRESERVEDKEY` has no Windows-key modifier flag.
pub fn preserved_key_specs(keymap: &Keymap) -> Vec<PreservedKeySpec> {
    let mut specs: Vec<PreservedKeySpec> = Vec::new();
    for binding in &keymap.bindings {
        let mods = binding.chord.mods;
        if mods.super_key || (!mods.ctrl && !mods.alt) {
            continue;
        }
        let mut tf_modifiers = 0u32;
        if mods.ctrl {
            tf_modifiers |= TF_MOD_CONTROL;
        }
        if mods.alt {
            tf_modifiers |= TF_MOD_ALT;
        }
        for vk in preserved_vks(binding.chord.key) {
            // First binding wins, matching `Keymap::lookup`.
            if specs
                .iter()
                .any(|existing| existing.vk == vk && existing.tf_modifiers == tf_modifiers)
            {
                continue;
            }
            specs.push(PreservedKeySpec {
                vk,
                tf_modifiers,
                action: binding.action,
            });
        }
    }
    specs
}

fn preserved_vks(key: KeyName) -> Vec<u16> {
    match key {
        KeyName::Space => vec![VK_SPACE],
        KeyName::Enter => vec![VK_RETURN],
        KeyName::Escape => vec![VK_ESCAPE],
        KeyName::Tab => vec![VK_TAB],
        KeyName::Backspace => vec![VK_BACK],
        KeyName::Delete => vec![VK_DELETE],
        KeyName::ZenkakuHankaku => vec![VK_KANJI, VK_OEM_AUTO, VK_OEM_ENLW],
        KeyName::Eisu => vec![VK_OEM_ATTN],
        KeyName::Kana => vec![VK_OEM_COPY, VK_KANA],
        KeyName::Muhenkan => vec![VK_NONCONVERT],
        KeyName::Henkan => vec![VK_CONVERT],
        KeyName::Char(c) if c.is_ascii_alphanumeric() => {
            vec![u16::from(c.to_ascii_uppercase() as u8)]
        }
        KeyName::Char(_) => Vec::new(),
    }
}

/// Windows virtual key → logical [`KeyName`] for the shared keymap.
///
/// The JIS mode keys collapse to one logical name each because their virtual key depends on the
/// keyboard driver: 半角/全角 arrives as `VK_KANJI`, `VK_OEM_AUTO` or `VK_OEM_ENLW`, and かな as
/// `VK_OEM_COPY` or `VK_KANA`. Everything else falls back to the translated character.
pub fn key_name(vk: u16, translated_char: Option<char>) -> Option<KeyName> {
    let name = match vk {
        VK_KANJI | VK_OEM_AUTO | VK_OEM_ENLW => KeyName::ZenkakuHankaku,
        VK_OEM_ATTN => KeyName::Eisu,
        VK_OEM_COPY | VK_KANA => KeyName::Kana,
        VK_CONVERT => KeyName::Henkan,
        VK_NONCONVERT => KeyName::Muhenkan,
        VK_SPACE => KeyName::Space,
        VK_RETURN => KeyName::Enter,
        VK_ESCAPE => KeyName::Escape,
        VK_TAB => KeyName::Tab,
        VK_BACK => KeyName::Backspace,
        VK_DELETE => KeyName::Delete,
        _ => KeyName::Char(translated_char.filter(|c| !c.is_control())?),
    };
    Some(name)
}

/// Resolves one keystroke against the mode-switch `keymap`.
///
/// Returns the action to perform when this key is a mode key, or `None` to let normal key routing
/// decide. The keymap is consulted *before* the 「command modifiers belong to the application」
/// rule in [`should_eat_key`], so an opt-in `Ctrl + Space` binding can be claimed.
pub fn mode_action(
    keymap: &Keymap,
    vk: u16,
    translated_char: Option<char>,
    modifiers: Modifiers,
    open: bool,
    composing: bool,
) -> Option<Action> {
    let key = key_name(vk, translated_char)?;
    let ctx = Ctx { open, composing };
    match keymap.resolve(key, modifiers, ctx) {
        Resolution::Consume(action) => Some(action),
        Resolution::Pass => None,
    }
}

/// Translates a Windows virtual key + optional Unicode character (from `ToUnicodeEx`) into a
/// logical [`KeyEvent`].
pub fn translate_vk(
    vk: u16,
    translated_char: Option<char>,
    modifiers: Modifiers,
) -> Option<KeyEvent> {
    let code = match vk {
        VK_SPACE => KeyCode::Space,
        VK_RETURN => KeyCode::Enter,
        VK_BACK => KeyCode::Backspace,
        VK_DELETE => KeyCode::Delete,
        VK_ESCAPE => KeyCode::Escape,
        VK_TAB => KeyCode::Tab,
        VK_LEFT => KeyCode::Left,
        VK_RIGHT => KeyCode::Right,
        VK_UP => KeyCode::Up,
        VK_DOWN => KeyCode::Down,
        VK_PRIOR => KeyCode::PageUp,
        VK_NEXT => KeyCode::PageDown,
        VK_HOME => KeyCode::Home,
        VK_END => KeyCode::End,
        VK_F6 => KeyCode::F6,
        VK_F7 => KeyCode::F7,
        VK_F8 => KeyCode::F8,
        VK_F9 => KeyCode::F9,
        VK_F10 => KeyCode::F10,
        VK_CONVERT => KeyCode::Henkan,
        VK_NONCONVERT => KeyCode::Muhenkan,
        VK_OEM_COPY => KeyCode::HiraganaKatakana,
        VK_OEM_ATTN => KeyCode::Eisu,
        _ => {
            let ch = translated_char.filter(|c| !c.is_control())?;
            KeyCode::Char(ch)
        }
    };
    Some(KeyEvent { code, modifiers })
}

/// Whether `OnTestKeyDown` should claim `key` given the current open/composing state.
///
/// This runs *without* mutating daemon state so `OnTestKeyDown` stays side-effect-free as
/// required by TSF. `keymap` decides the mode keys first; the rest of the rule is unchanged —
/// command shortcuts and, while the IME is closed, everything else go to the application.
pub fn should_eat_key(
    keymap: &Keymap,
    vk: u16,
    translated_char: Option<char>,
    modifiers: Modifiers,
    is_open: bool,
    is_composing: bool,
) -> bool {
    if mode_action(
        keymap,
        vk,
        translated_char,
        modifiers,
        is_open,
        is_composing,
    )
    .is_some()
    {
        return true;
    }
    if !is_open || modifiers.has_command() {
        return false;
    }
    let Some(event) = translate_vk(vk, translated_char, modifiers) else {
        return false;
    };
    if is_composing {
        // While composing, converting, or in LatinComposing, the daemon owns all typing,
        // navigation, conversion, and commit keys.
        true
    } else {
        // While idle, only claim keys that can begin a Japanese or Shift-Latin composition.
        match event.code {
            KeyCode::Char(c) => {
                if event.modifiers.shift {
                    c.is_ascii_alphabetic()
                } else {
                    is_idle_romaji_starter(c)
                }
            }
            _ => false,
        }
    }
}

fn is_idle_romaji_starter(c: char) -> bool {
    c.is_ascii_lowercase() || matches!(c, '-' | '.' | ',' | '?' | '!' | '[' | ']' | '/' | '~')
}

#[cfg(test)]
mod tests {
    use super::*;
    use nayuta_proto::keymap::Action;

    fn default_keymap() -> Keymap {
        Keymap::default()
    }

    fn eat(vk: u16, ch: Option<char>, modifiers: Modifiers, open: bool, composing: bool) -> bool {
        should_eat_key(&default_keymap(), vk, ch, modifiers, open, composing)
    }

    #[test]
    fn toggle_keys_are_recognized_in_both_open_and_closed_states() {
        let plain = Modifiers::none();
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        assert!(eat(VK_OEM_AUTO, None, plain, false, false));
        assert!(eat(VK_OEM_ENLW, None, plain, true, false));
        assert!(eat(VK_KANJI, None, plain, false, false));
        // `Alt + `~`` only carries a character when `ToUnicodeEx` produced one.
        assert!(eat(VK_OEM_3, Some('`'), alt, false, false));
        // Plain backtick on a US keyboard is NOT a toggle.
        assert!(!eat(VK_OEM_3, Some('`'), plain, false, false));
    }

    #[test]
    fn mode_keys_map_to_logical_names_dispatched_by_the_shared_keymap() {
        let plain = Modifiers::none();
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let keymap = default_keymap();

        // 半角/全角 is one logical key, whichever VK the keyboard driver reports.
        for vk in [VK_KANJI, VK_OEM_AUTO, VK_OEM_ENLW] {
            assert_eq!(
                key_name(vk, None),
                Some(KeyName::ZenkakuHankaku),
                "vk={vk:#x}"
            );
            assert_eq!(
                mode_action(&keymap, vk, None, plain, true, false),
                Some(Action::ToggleOpen),
                "vk={vk:#x}"
            );
        }
        assert_eq!(
            mode_action(&keymap, VK_OEM_3, Some('`'), alt, true, false),
            Some(Action::ToggleOpen)
        );

        // 英数 closes, かな opens (both the OEM key and the JIS かな key).
        assert_eq!(
            mode_action(&keymap, VK_OEM_ATTN, None, plain, true, false),
            Some(Action::ToAlphanumeric)
        );
        assert_eq!(
            mode_action(&keymap, VK_OEM_COPY, None, plain, false, false),
            Some(Action::ToHiragana)
        );
        assert_eq!(
            mode_action(&keymap, VK_KANA, None, plain, false, false),
            Some(Action::ToHiragana)
        );

        // Ctrl / Super must never be swallowed by a *default* mode key (Ctrl+KANA, ...).
        for vk in [
            VK_KANJI,
            VK_OEM_AUTO,
            VK_OEM_ENLW,
            VK_OEM_ATTN,
            VK_OEM_COPY,
            VK_KANA,
        ] {
            assert_eq!(
                mode_action(&keymap, vk, None, ctrl, true, false),
                None,
                "vk={vk:#x}"
            );
            assert!(!eat(vk, None, ctrl, true, false), "vk={vk:#x}");
        }
        assert_eq!(
            mode_action(
                &keymap,
                VK_OEM_3,
                Some('`'),
                Modifiers { ctrl: true, ..alt },
                true,
                false
            ),
            None
        );

        // Ordinary typing keys are not mode keys.
        assert_eq!(
            mode_action(&keymap, VK_SPACE, Some(' '), plain, true, false),
            None
        );
        assert_eq!(
            mode_action(&keymap, 0x41, Some('a'), plain, true, false),
            None
        );
    }

    #[test]
    fn a_user_binding_can_claim_ctrl_space() {
        let mut keymap = default_keymap();
        keymap.bindings.insert(
            0,
            nayuta_proto::keymap::Binding {
                chord: nayuta_proto::keymap::Chord::ctrl(KeyName::Space),
                action: Action::ToggleOpen,
            },
        );
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        // Claimed when bound, and only then: this is the P1 guarantee that moved the decision out
        // of `should_eat_key`'s blanket `has_command()` early return.
        assert!(should_eat_key(
            &keymap,
            VK_SPACE,
            Some(' '),
            ctrl,
            false,
            false
        ));
        assert!(!should_eat_key(
            &default_keymap(),
            VK_SPACE,
            Some(' '),
            ctrl,
            false,
            false
        ));
        // Plain Space is never claimed, bound or not.
        assert!(!should_eat_key(
            &keymap,
            VK_SPACE,
            Some(' '),
            Modifiers::none(),
            true,
            false
        ));
        // Other Ctrl chords stay with the application.
        assert!(!should_eat_key(&keymap, 0x43, Some('c'), ctrl, true, true));
    }

    #[test]
    fn idle_only_eats_romaji_starters_and_shift_letters() {
        let plain = Modifiers::none();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::none()
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };

        assert!(eat(0x41, Some('a'), plain, true, false));
        assert!(eat(0x52, Some('R'), shift, true, false));
        assert!(eat(0xBC, Some(','), plain, true, false));

        // Digits, Space, Enter, Backspace, Escape pass through when idle.
        assert!(!eat(0x31, Some('1'), plain, true, false));
        assert!(!eat(VK_SPACE, Some(' '), plain, true, false));
        assert!(!eat(VK_RETURN, None, plain, true, false));
        assert!(!eat(VK_BACK, None, plain, true, false));
        assert!(!eat(VK_ESCAPE, None, plain, true, false));

        // Command shortcuts (Ctrl+C, Ctrl+A) always pass through.
        assert!(!eat(0x43, Some('c'), ctrl, true, false));
        assert!(!eat(0x43, Some('c'), ctrl, true, true));

        // When IME is closed, even letters pass through.
        assert!(!eat(0x41, Some('a'), plain, false, false));
    }

    #[test]
    fn composing_eats_navigation_conversion_and_function_keys() {
        let plain = Modifiers::none();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::none()
        };
        for vk in [
            VK_SPACE,
            VK_RETURN,
            VK_BACK,
            VK_ESCAPE,
            VK_TAB,
            VK_LEFT,
            VK_RIGHT,
            VK_UP,
            VK_DOWN,
            VK_F6,
            VK_F7,
            VK_F9,
            VK_F10,
            VK_CONVERT,
            VK_NONCONVERT,
        ] {
            assert!(eat(vk, None, plain, true, true), "vk={vk:#x}");
        }
        assert!(eat(VK_RETURN, None, shift, true, true));
        assert_eq!(
            translate_vk(VK_F6, None, plain),
            Some(KeyEvent::plain(KeyCode::F6))
        );
        assert_eq!(
            translate_vk(VK_CONVERT, None, plain),
            Some(KeyEvent::plain(KeyCode::Henkan))
        );
    }

    #[test]
    fn preserved_key_specs_include_ctrl_space_and_preserve_priority() {
        use nayuta_proto::keymap::{Binding, Chord};

        let keymap = Keymap {
            bindings: vec![
                Binding {
                    chord: Chord::plain(KeyName::ZenkakuHankaku),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord::ctrl(KeyName::Space),
                    action: Action::ToHiragana,
                },
                Binding {
                    chord: Chord::ctrl(KeyName::Space),
                    action: Action::ToAlphanumeric,
                },
                Binding {
                    chord: Chord::alt(KeyName::Char('`')),
                    action: Action::ToggleOpen,
                },
                Binding {
                    chord: Chord {
                        key: KeyName::Space,
                        mods: Modifiers {
                            super_key: true,
                            ..Modifiers::none()
                        },
                    },
                    action: Action::ToggleOpen,
                },
            ],
        };
        let specs = preserved_key_specs(&keymap);
        assert_eq!(
            specs,
            vec![PreservedKeySpec {
                vk: VK_SPACE,
                tf_modifiers: TF_MOD_CONTROL,
                action: Action::ToHiragana,
            }]
        );
    }
}
