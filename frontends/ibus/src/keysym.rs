//! X11 KeySym + IBus modifier mask to [`nayuta_proto::KeyEvent`].
//!
//! IBus hands the engine raw X11 KeySyms and an OR-ed mask of modifier bits. The daemon only
//! understands OS-independent logical keys (`docs/PROTOCOL.md` §2), so every frontend normalises
//! its platform key codes here before any IPC happens.

use nayuta_proto::keymap::KeyName;
use nayuta_proto::{KeyCode, KeyEvent, Modifiers};

/// `IBUS_SHIFT_MASK`.
pub const IBUS_SHIFT_MASK: u32 = 1 << 0;
/// `IBUS_LOCK_MASK` (Caps Lock).
pub const IBUS_LOCK_MASK: u32 = 1 << 1;
/// `IBUS_CONTROL_MASK`.
pub const IBUS_CONTROL_MASK: u32 = 1 << 2;
/// `IBUS_MOD1_MASK`, the Alt key on every common layout.
pub const IBUS_MOD1_MASK: u32 = 1 << 3;
/// `IBUS_MOD4_MASK`, Super on most X11 layouts.
pub const IBUS_MOD4_MASK: u32 = 1 << 6;
/// `IBUS_SUPER_MASK`.
pub const IBUS_SUPER_MASK: u32 = 1 << 26;
/// `IBUS_HYPER_MASK`.
pub const IBUS_HYPER_MASK: u32 = 1 << 27;
/// `IBUS_META_MASK`.
pub const IBUS_META_MASK: u32 = 1 << 28;
/// `IBUS_RELEASE_MASK`: set on key *release* events. The IME only consumes presses.
pub const IBUS_RELEASE_MASK: u32 = 1 << 30;

/// X11 KeySyms used by [`translate`].
pub mod key {
    /// `XK_space`.
    pub const SPACE: u32 = 0x0020;
    /// `XK_Return`.
    pub const RETURN: u32 = 0xff0d;
    /// `XK_KP_Enter`.
    pub const KP_ENTER: u32 = 0xff8d;
    /// `XK_KP_Space`.
    pub const KP_SPACE: u32 = 0xff80;
    /// `XK_BackSpace`.
    pub const BACKSPACE: u32 = 0xff08;
    /// `XK_Tab`.
    pub const TAB: u32 = 0xff09;
    /// `XK_ISO_Left_Tab` (Shift+Tab on X11).
    pub const ISO_LEFT_TAB: u32 = 0xfe20;
    /// `XK_Escape`.
    pub const ESCAPE: u32 = 0xff1b;
    /// `XK_Delete`.
    pub const DELETE: u32 = 0xffff;
    /// `XK_Home`.
    pub const HOME: u32 = 0xff50;
    /// `XK_Left`.
    pub const LEFT: u32 = 0xff51;
    /// `XK_Up`.
    pub const UP: u32 = 0xff52;
    /// `XK_Right`.
    pub const RIGHT: u32 = 0xff53;
    /// `XK_Down`.
    pub const DOWN: u32 = 0xff54;
    /// `XK_Page_Up`.
    pub const PAGE_UP: u32 = 0xff55;
    /// `XK_Page_Down`.
    pub const PAGE_DOWN: u32 = 0xff56;
    /// `XK_End`.
    pub const END: u32 = 0xff57;
    /// `XK_F6`.
    pub const F6: u32 = 0xffc3;
    /// `XK_F7`.
    pub const F7: u32 = 0xffc4;
    /// `XK_F8`.
    pub const F8: u32 = 0xffc5;
    /// `XK_F9`.
    pub const F9: u32 = 0xffc6;
    /// `XK_F10`.
    pub const F10: u32 = 0xffc7;
    /// `XK_Muhenkan`.
    pub const MUHENKAN: u32 = 0xff22;
    /// `XK_Henkan`.
    pub const HENKAN: u32 = 0xff23;
    /// `XK_Hiragana_Katakana`.
    pub const HIRAGANA_KATAKANA: u32 = 0xff27;
    /// `XK_Eisu_toggle`.
    pub const EISU_TOGGLE: u32 = 0xff30;
}

/// IBus modifier mask to [`Modifiers`].
pub fn modifiers(state: u32) -> Modifiers {
    Modifiers {
        shift: state & IBUS_SHIFT_MASK != 0,
        ctrl: state & IBUS_CONTROL_MASK != 0,
        alt: state & (IBUS_MOD1_MASK | IBUS_META_MASK) != 0,
        super_key: state & (IBUS_SUPER_MASK | IBUS_HYPER_MASK | IBUS_MOD4_MASK) != 0,
    }
}

/// Translates one IBus key event.
///
/// Returns `None` for key releases and for KeySyms the IME has no interest in (dead keys, media
/// keys, ...): the engine answers `false` and IBus forwards the key to the application.
pub fn translate(keyval: u32, state: u32) -> Option<KeyEvent> {
    if state & IBUS_RELEASE_MASK != 0 {
        return None;
    }
    let mut modifiers = modifiers(state);
    // `XK_ISO_Left_Tab` *is* Shift+Tab, but some toolkits report it without `IBUS_SHIFT_MASK`;
    // forcing Shift keeps the daemon's reverse ambiguity jump reachable on every frontend.
    if keyval == key::ISO_LEFT_TAB {
        modifiers.shift = true;
    }
    let code = code(keyval, modifiers.shift)?;
    Some(KeyEvent { code, modifiers })
}

/// Mode-key name for `keyval`, matching the shared `nayuta_proto::keymap` vocabulary.
///
/// This is the same normalisation the Windows TSF frontend does for VK codes, so one keymap in
/// `config.toml` describes the same physical keys on every desktop.
pub fn key_name(keyval: u32, shift: bool) -> Option<KeyName> {
    use key::*;
    let name = match keyval {
        SPACE | KP_SPACE => KeyName::Space,
        RETURN | KP_ENTER => KeyName::Enter,
        ESCAPE => KeyName::Escape,
        TAB | ISO_LEFT_TAB => KeyName::Tab,
        BACKSPACE => KeyName::Backspace,
        DELETE => KeyName::Delete,
        MUHENKAN => KeyName::Muhenkan,
        HENKAN => KeyName::Henkan,
        HIRAGANA_KATAKANA => KeyName::ZenkakuHankaku,
        EISU_TOGGLE => KeyName::Eisu,
        _ => return printable(keyval, shift).map(KeyName::Char),
    };
    Some(name)
}

/// Logical key for `keyval`, or `None` when the IME ignores it.
pub fn code(keyval: u32, shift: bool) -> Option<KeyCode> {
    use key::*;
    let code = match keyval {
        SPACE | KP_SPACE => KeyCode::Space,
        RETURN | KP_ENTER => KeyCode::Enter,
        BACKSPACE => KeyCode::Backspace,
        DELETE => KeyCode::Delete,
        ESCAPE => KeyCode::Escape,
        TAB | ISO_LEFT_TAB => KeyCode::Tab,
        LEFT => KeyCode::Left,
        RIGHT => KeyCode::Right,
        UP => KeyCode::Up,
        DOWN => KeyCode::Down,
        PAGE_UP => KeyCode::PageUp,
        PAGE_DOWN => KeyCode::PageDown,
        HOME => KeyCode::Home,
        END => KeyCode::End,
        F6 => KeyCode::F6,
        F7 => KeyCode::F7,
        F8 => KeyCode::F8,
        F9 => KeyCode::F9,
        F10 => KeyCode::F10,
        MUHENKAN => KeyCode::Muhenkan,
        HENKAN => KeyCode::Henkan,
        HIRAGANA_KATAKANA => KeyCode::HiraganaKatakana,
        EISU_TOGGLE => KeyCode::Eisu,
        _ => KeyCode::Char(printable(keyval, shift)?),
    };
    Some(code)
}

/// Unicode character carried by a (printable) KeySym.
///
/// X11 puts Latin-1 characters at their own code points, uses `0x01000000 + code point` for
/// everything else, and relies on the Shift modifier for the upper-case form of a lower-case
/// KeySym. Returning the shifted form keeps the daemon's Idle-state "uppercase passes through,
/// lowercase starts romaji" rule correct for keyboards that send `a` + Shift.
pub fn printable(keyval: u32, shift: bool) -> Option<char> {
    let ch = if (0x21..=0x7e).contains(&keyval) || (0xa0..=0xff).contains(&keyval) {
        char::from_u32(keyval)
    } else if (0x0100_0100..=0x0110_ffff).contains(&keyval) {
        char::from_u32(keyval & 0x00ff_ffff)
    } else {
        None
    }?;
    if shift && ch.is_ascii_lowercase() {
        Some(ch.to_ascii_uppercase())
    } else {
        Some(ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(keyval: u32, state: u32) -> KeyEvent {
        translate(keyval, state).expect("key should translate")
    }

    #[test]
    fn releases_are_never_consumed() {
        assert_eq!(translate(b'a'.into(), IBUS_RELEASE_MASK), None);
        assert_eq!(
            translate(key::RETURN, IBUS_RELEASE_MASK | IBUS_SHIFT_MASK),
            None
        );
    }

    #[test]
    fn ascii_keyvals_become_characters() {
        assert_eq!(event(b'a'.into(), 0).code, KeyCode::Char('a'));
        assert_eq!(event(b'?'.into(), 0).code, KeyCode::Char('?'));
        assert_eq!(event(b'7'.into(), 0).code, KeyCode::Char('7'));
        assert!(event(b'a'.into(), 0).modifiers == Modifiers::none());
    }

    #[test]
    fn shift_produces_the_upper_case_character() {
        let shifted = event(b'a'.into(), IBUS_SHIFT_MASK);
        assert_eq!(shifted.code, KeyCode::Char('A'));
        assert!(shifted.modifiers.shift);

        // An upper-case KeySym with Shift must stay upper case.
        assert_eq!(
            event(b'A'.into(), IBUS_SHIFT_MASK).code,
            KeyCode::Char('A')
        );
    }

    #[test]
    fn modifier_masks_map_to_modifiers() {
        assert!(event(b'a'.into(), IBUS_CONTROL_MASK).modifiers.ctrl);
        assert!(event(b'a'.into(), IBUS_MOD1_MASK).modifiers.alt);
        assert!(event(b'a'.into(), IBUS_SUPER_MASK).modifiers.super_key);
        assert!(event(b'a'.into(), IBUS_MOD4_MASK).modifiers.super_key);
        assert!(event(b'a'.into(), IBUS_META_MASK).modifiers.alt);
        assert_eq!(event(b'a'.into(), IBUS_LOCK_MASK).modifiers, Modifiers::none());
    }

    #[test]
    fn navigation_and_function_keys_map_one_by_one() {
        let table = [
            (key::SPACE, KeyCode::Space),
            (key::KP_SPACE, KeyCode::Space),
            (key::RETURN, KeyCode::Enter),
            (key::KP_ENTER, KeyCode::Enter),
            (key::BACKSPACE, KeyCode::Backspace),
            (key::DELETE, KeyCode::Delete),
            (key::ESCAPE, KeyCode::Escape),
            (key::TAB, KeyCode::Tab),
            (key::ISO_LEFT_TAB, KeyCode::Tab),
            (key::LEFT, KeyCode::Left),
            (key::RIGHT, KeyCode::Right),
            (key::UP, KeyCode::Up),
            (key::DOWN, KeyCode::Down),
            (key::PAGE_UP, KeyCode::PageUp),
            (key::PAGE_DOWN, KeyCode::PageDown),
            (key::HOME, KeyCode::Home),
            (key::END, KeyCode::End),
            (key::F6, KeyCode::F6),
            (key::F7, KeyCode::F7),
            (key::F8, KeyCode::F8),
            (key::F9, KeyCode::F9),
            (key::F10, KeyCode::F10),
            (key::MUHENKAN, KeyCode::Muhenkan),
            (key::HENKAN, KeyCode::Henkan),
            (key::HIRAGANA_KATAKANA, KeyCode::HiraganaKatakana),
            (key::EISU_TOGGLE, KeyCode::Eisu),
        ];
        for (keyval, expected) in table {
            assert_eq!(event(keyval, 0).code, expected, "keyval {keyval:#x}");
        }
    }

    #[test]
    fn unicode_keysyms_cover_kana_and_symbols() {
        // U+3042 HIRAGANA LETTER A, encoded as a Unicode KeySym.
        let kana = event(0x0100_3042, 0);
        assert_eq!(kana.code, KeyCode::Char('あ'));
        // U+FF01 FULLWIDTH EXCLAMATION MARK.
        assert_eq!(
            event(0x0100_ff01, 0).code,
            KeyCode::Char('！')
        );
    }

    #[test]
    fn iso_left_tab_always_carries_shift() {
        // Even with an empty modifier mask, Shift+Tab must reach the daemon as a shifted Tab.
        let left_tab = event(key::ISO_LEFT_TAB, 0);
        assert_eq!(left_tab.code, KeyCode::Tab);
        assert!(left_tab.modifiers.shift, "ISO_Left_Tab implies Shift");
        // Plain Tab stays unshifted.
        assert!(!event(key::TAB, 0).modifiers.shift);
        // A mask that already reports Shift is unchanged.
        let shifted = event(key::ISO_LEFT_TAB, IBUS_SHIFT_MASK);
        assert!(shifted.modifiers.shift);
        assert_eq!(shifted.code, KeyCode::Tab);
    }

    #[test]
    fn unknown_keysyms_are_ignored() {
        assert_eq!(translate(0x0ffd, 0), None); // XF86_AudioPlay-ish
        assert_eq!(translate(0, 0), None);
        assert_eq!(printable(0x0, false), None);
    }
}
