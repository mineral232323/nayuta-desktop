//! Windows virtual-key (`VK_*`) translation to `nayuta_proto::KeyEvent`.
//!
//! Kept OS-independent so all key-routing and `OnTestKeyDown` decisions can be thoroughly
//! unit-tested on Linux as well as Windows.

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

/// Whether this keystroke toggles Japanese input mode ON/OFF (半角/全角 or `Alt + ~`).
pub fn is_ime_toggle_key(vk: u16, modifiers: Modifiers) -> bool {
    if matches!(vk, VK_KANJI | VK_OEM_AUTO | VK_OEM_ENLW) && !modifiers.ctrl && !modifiers.super_key
    {
        return true;
    }
    // US keyboard standard Japanese toggle: Alt + ` (~)
    vk == VK_OEM_3 && modifiers.alt && !modifiers.ctrl && !modifiers.super_key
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
/// required by TSF.
pub fn should_eat_key(
    vk: u16,
    translated_char: Option<char>,
    modifiers: Modifiers,
    is_open: bool,
    is_composing: bool,
) -> bool {
    if is_ime_toggle_key(vk, modifiers) {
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

    #[test]
    fn toggle_keys_are_recognized_in_both_open_and_closed_states() {
        let plain = Modifiers::none();
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        assert!(should_eat_key(VK_OEM_AUTO, None, plain, false, false));
        assert!(should_eat_key(VK_OEM_ENLW, None, plain, true, false));
        assert!(should_eat_key(VK_KANJI, None, plain, false, false));
        assert!(should_eat_key(VK_OEM_3, Some('`'), alt, false, false));
        // Plain backtick on US keyboard is NOT a toggle.
        assert!(!is_ime_toggle_key(VK_OEM_3, plain));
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

        assert!(should_eat_key(0x41, Some('a'), plain, true, false));
        assert!(should_eat_key(0x52, Some('R'), shift, true, false));
        assert!(should_eat_key(0xBC, Some(','), plain, true, false));

        // Digits, Space, Enter, Backspace, Escape pass through when idle.
        assert!(!should_eat_key(0x31, Some('1'), plain, true, false));
        assert!(!should_eat_key(VK_SPACE, Some(' '), plain, true, false));
        assert!(!should_eat_key(VK_RETURN, None, plain, true, false));
        assert!(!should_eat_key(VK_BACK, None, plain, true, false));
        assert!(!should_eat_key(VK_ESCAPE, None, plain, true, false));

        // Command shortcuts (Ctrl+C, Ctrl+A) always pass through.
        assert!(!should_eat_key(0x43, Some('c'), ctrl, true, false));
        assert!(!should_eat_key(0x43, Some('c'), ctrl, true, true));

        // When IME is closed, even letters pass through.
        assert!(!should_eat_key(0x41, Some('a'), plain, false, false));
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
            assert!(should_eat_key(vk, None, plain, true, true), "vk={vk:#x}");
        }
        assert!(should_eat_key(VK_RETURN, None, shift, true, true));
        assert_eq!(
            translate_vk(VK_F6, None, plain),
            Some(KeyEvent::plain(KeyCode::F6))
        );
        assert_eq!(
            translate_vk(VK_CONVERT, None, plain),
            Some(KeyEvent::plain(KeyCode::Henkan))
        );
    }
}
