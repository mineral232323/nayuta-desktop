//! # nayuta-client-ffi
//!
//! C ABI for `nayuta-client`, so C++ (`fcitx5`, Windows TSF) and Swift (IMKit) frontends link a
//! static library instead of reimplementing the IPC protocol.
//!
//! Guarantees:
//! * every `extern "C"` entry point is wrapped in [`std::panic::catch_unwind`];
//! * every pointer is checked for null (an absent client returns `0` / a failed update, never a
//!   crash);
//! * [`nayuta_ui_update_free`] releases every string and array it handed out.

#![deny(missing_debug_implementations)]
// The `extern "C"` entry points document null safety in C terms: every pointer is checked before
// use, so they are safe to call from C with any pointer value, including NULL.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::{Mutex, MutexGuard};

use nayuta_client::{ClientConfig, NayutaClient as Client};
use nayuta_proto::exclusion::AppExclusions;
use nayuta_proto::keymap::{Action, Ctx, KeyName, Keymap, Resolution};
use nayuta_proto::{InputMode, KeyCode, KeyEvent, Modifiers, PreeditStyle, UiUpdate};

/// Key codes understood by the daemon (`docs/PROTOCOL.md` §5).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NayutaKeyCode {
    NayutaKeyChar = 0,
    NayutaKeySpace,
    NayutaKeyEnter,
    NayutaKeyBackspace,
    NayutaKeyDelete,
    NayutaKeyEscape,
    NayutaKeyTab,
    NayutaKeyLeft,
    NayutaKeyRight,
    NayutaKeyUp,
    NayutaKeyDown,
    NayutaKeyPageUp,
    NayutaKeyPageDown,
    NayutaKeyHome,
    NayutaKeyEnd,
    NayutaKeyF6,
    NayutaKeyF7,
    NayutaKeyF8,
    NayutaKeyF9,
    NayutaKeyF10,
    NayutaKeyMuhenkan,
    NayutaKeyHenkan,
    NayutaKeyHiraganaKatakana,
    NayutaKeyEisu,
}

/// Input mode (`NayutaInputMode`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NayutaInputMode {
    NayutaInputHiragana = 0,
    NayutaInputAlphanumeric = 1,
}

/// What a mode key does, as resolved against the shared keymap.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NayutaModeAction {
    /// Not a mode key, or no keymap is loaded: the frontend handles the key as usual.
    NayutaModeNone = 0,
    /// Flip between Japanese and direct input.
    NayutaModeToggle = 1,
    /// Switch to direct input (英数).
    NayutaModeAlphanumeric = 2,
    /// Switch to Japanese input (かな).
    NayutaModeHiragana = 3,
}

/// Preedit styling.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NayutaPreeditStyle {
    NayutaPreeditPlain = 0,
    NayutaPreeditUnderline = 1,
    NayutaPreeditSelected = 2,
    NayutaPreeditAmbiguous = 3,
}

/// One key press from the frontend.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NayutaKeyEvent {
    pub code: NayutaKeyCode,
    /// UTF-32 character, valid when `code == NAYUTA_KEY_CHAR`.
    pub unicode_char: u32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

/// One styled run of preedit text (`text` is UTF-8 and owned by the update).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NayutaPreeditSpan {
    pub text: *const c_char,
    pub style: NayutaPreeditStyle,
}

/// One candidate (`annotation` is nullable and owned by the update).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NayutaCandidateItem {
    pub surface: *const c_char,
    pub annotation: *const c_char,
}

/// What the frontend must render. Free it with [`nayuta_ui_update_free`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NayutaUiUpdate {
    /// `false` when the request failed (the frontend should pass the key through).
    pub ok: bool,
    pub handled: bool,
    pub commit_text: *const c_char,
    pub aux_text: *const c_char,
    pub preedit: *const NayutaPreeditSpan,
    pub preedit_len: usize,
    /// Character offset of the caret inside the flattened `preedit`, or `-1` when unspecified.
    pub preedit_cursor: i32,
    pub candidates: *const NayutaCandidateItem,
    pub candidates_len: usize,
    pub candidate_cursor: usize,
    pub candidate_page_size: usize,
    pub has_live_timer: bool,
    pub live_convert_after_ms: u32,
    /// `has_mode` is `false` when this update reports no mode change.
    pub has_mode: bool,
    pub mode: NayutaInputMode,
}

/// Opaque client handle (`NayutaClient` in the generated header).
pub struct NayutaClient {
    client: Mutex<Client>,
}

impl std::fmt::Debug for NayutaClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NayutaClient").finish()
    }
}

/// Runs `body`, returning `fallback` instead of letting a panic cross the FFI boundary.
fn catch<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(_) => {
            // A panic must never unwind into C; the fallback (null handle / failed update) tells
            // the frontend to pass the key through.
            fallback
        }
    }
}

unsafe fn handle<'a>(client: *mut NayutaClient) -> Option<&'a NayutaClient> {
    client.as_ref()
}

fn lock(client: &NayutaClient) -> MutexGuard<'_, Client> {
    client
        .client
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

unsafe fn optional_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(str::to_string)
}

fn owned_string(value: Option<String>) -> *const c_char {
    match value {
        Some(text) => match CString::new(text) {
            Ok(text) => text.into_raw() as *const c_char,
            Err(_) => ptr::null(),
        },
        None => ptr::null(),
    }
}

fn key_event(event: &NayutaKeyEvent) -> Option<KeyEvent> {
    let code = match event.code {
        NayutaKeyCode::NayutaKeyChar => KeyCode::Char(char::from_u32(event.unicode_char)?),
        NayutaKeyCode::NayutaKeySpace => KeyCode::Space,
        NayutaKeyCode::NayutaKeyEnter => KeyCode::Enter,
        NayutaKeyCode::NayutaKeyBackspace => KeyCode::Backspace,
        NayutaKeyCode::NayutaKeyDelete => KeyCode::Delete,
        NayutaKeyCode::NayutaKeyEscape => KeyCode::Escape,
        NayutaKeyCode::NayutaKeyTab => KeyCode::Tab,
        NayutaKeyCode::NayutaKeyLeft => KeyCode::Left,
        NayutaKeyCode::NayutaKeyRight => KeyCode::Right,
        NayutaKeyCode::NayutaKeyUp => KeyCode::Up,
        NayutaKeyCode::NayutaKeyDown => KeyCode::Down,
        NayutaKeyCode::NayutaKeyPageUp => KeyCode::PageUp,
        NayutaKeyCode::NayutaKeyPageDown => KeyCode::PageDown,
        NayutaKeyCode::NayutaKeyHome => KeyCode::Home,
        NayutaKeyCode::NayutaKeyEnd => KeyCode::End,
        NayutaKeyCode::NayutaKeyF6 => KeyCode::F6,
        NayutaKeyCode::NayutaKeyF7 => KeyCode::F7,
        NayutaKeyCode::NayutaKeyF8 => KeyCode::F8,
        NayutaKeyCode::NayutaKeyF9 => KeyCode::F9,
        NayutaKeyCode::NayutaKeyF10 => KeyCode::F10,
        NayutaKeyCode::NayutaKeyMuhenkan => KeyCode::Muhenkan,
        NayutaKeyCode::NayutaKeyHenkan => KeyCode::Henkan,
        NayutaKeyCode::NayutaKeyHiraganaKatakana => KeyCode::HiraganaKatakana,
        NayutaKeyCode::NayutaKeyEisu => KeyCode::Eisu,
    };
    Some(KeyEvent {
        code,
        modifiers: Modifiers {
            shift: event.shift,
            ctrl: event.ctrl,
            alt: event.alt,
            super_key: event.super_key,
        },
    })
}

/// C view of [`InputMode`].
fn input_mode(mode: InputMode) -> NayutaInputMode {
    match mode {
        InputMode::Hiragana => NayutaInputMode::NayutaInputHiragana,
        InputMode::Alphanumeric => NayutaInputMode::NayutaInputAlphanumeric,
    }
}

/// [`InputMode`] of a C value; unknown values fall back to Japanese input.
fn proto_input_mode(mode: NayutaInputMode) -> InputMode {
    match mode {
        NayutaInputMode::NayutaInputAlphanumeric => InputMode::Alphanumeric,
        NayutaInputMode::NayutaInputHiragana => InputMode::Hiragana,
    }
}

fn preedit_style(style: PreeditStyle) -> NayutaPreeditStyle {
    match style {
        PreeditStyle::Plain => NayutaPreeditStyle::NayutaPreeditPlain,
        PreeditStyle::Underline => NayutaPreeditStyle::NayutaPreeditUnderline,
        PreeditStyle::Selected => NayutaPreeditStyle::NayutaPreeditSelected,
        PreeditStyle::Ambiguous => NayutaPreeditStyle::NayutaPreeditAmbiguous,
    }
}

/// Allocates the C view of `update`. Free it with [`nayuta_ui_update_free`].
fn boxed_update(update: UiUpdate) -> *mut NayutaUiUpdate {
    let preedit: Vec<NayutaPreeditSpan> = update
        .preedit
        .iter()
        .map(|span| NayutaPreeditSpan {
            text: owned_string(Some(span.text.clone())),
            style: preedit_style(span.style),
        })
        .collect();
    let preedit_len = preedit.len();
    let preedit_ptr = if preedit_len == 0 {
        ptr::null()
    } else {
        Box::into_raw(preedit.into_boxed_slice()) as *const NayutaPreeditSpan
    };

    let candidates: Vec<NayutaCandidateItem> = update
        .candidates
        .as_ref()
        .map(|list| {
            list.items
                .iter()
                .map(|item| NayutaCandidateItem {
                    surface: owned_string(Some(item.surface.clone())),
                    annotation: owned_string(item.annotation.clone()),
                })
                .collect()
        })
        .unwrap_or_default();
    let candidates_len = candidates.len();
    let candidates_ptr = if candidates_len == 0 {
        ptr::null()
    } else {
        Box::into_raw(candidates.into_boxed_slice()) as *const NayutaCandidateItem
    };

    let (cursor, page_size) = update
        .candidates
        .as_ref()
        .map(|list| (list.cursor, list.page_size))
        .unwrap_or((0, 0));

    let boxed = Box::new(NayutaUiUpdate {
        ok: true,
        handled: update.handled,
        commit_text: owned_string(update.commit_text),
        aux_text: owned_string(update.aux_text),
        preedit: preedit_ptr,
        preedit_len,
        preedit_cursor: update
            .preedit_cursor
            .and_then(|pos| i32::try_from(pos).ok())
            .unwrap_or(-1),
        candidates: candidates_ptr,
        candidates_len,
        candidate_cursor: cursor,
        candidate_page_size: page_size,
        has_live_timer: update.live_convert_after_ms.is_some(),
        live_convert_after_ms: update.live_convert_after_ms.unwrap_or(0),
        has_mode: update.mode.is_some(),
        mode: input_mode(update.mode.unwrap_or(InputMode::Hiragana)),
    });
    Box::into_raw(boxed)
}

/// Failed update: `ok = false` tells the frontend to pass the key through.
fn failed_update() -> *mut NayutaUiUpdate {
    Box::into_raw(Box::new(NayutaUiUpdate {
        ok: false,
        handled: false,
        commit_text: ptr::null(),
        aux_text: ptr::null(),
        preedit: ptr::null(),
        preedit_len: 0,
        preedit_cursor: -1,
        candidates: ptr::null(),
        candidates_len: 0,
        candidate_cursor: 0,
        candidate_page_size: 0,
        has_live_timer: false,
        live_convert_after_ms: 0,
        has_mode: false,
        mode: NayutaInputMode::NayutaInputHiragana,
    }))
}

/// Runs `call` and returns the resulting C update; failures produce a `ok == false` update.
fn update_from<F>(client: *mut NayutaClient, call: F) -> *mut NayutaUiUpdate
where
    F: FnOnce(&mut Client) -> Result<UiUpdate, nayuta_client::ClientError>,
{
    match catch_unwind(AssertUnwindSafe(|| {
        let Some(client) = (unsafe { handle(client) }) else {
            return failed_update();
        };
        let mut guard = lock(client);
        match call(&mut guard) {
            Ok(update) => boxed_update(update),
            Err(error) => {
                tracing_error(&error.to_string());
                failed_update()
            }
        }
    })) {
        Ok(update) => update,
        Err(_) => failed_update(),
    }
}

fn tracing_error(message: &str) {
    // No logger is installed by default; keep the message available when debugging with a
    // debugger attached (`NAYUTA_FFI_LOG=1` prints it to stderr).
    if std::env::var_os("NAYUTA_FFI_LOG").is_some() {
        eprintln!("nayuta-client-ffi: {message}");
    }
}

/// Connects (auto-spawning the daemon when needed); `NULL` on failure.
///
/// `client_name` may be `NULL`. The endpoint comes from `NAYUTA_SOCKET_PATH` or the per-user
/// default.
#[no_mangle]
pub extern "C" fn nayuta_client_new(client_name: *const c_char) -> *mut NayutaClient {
    catch(ptr::null_mut(), || {
        let name = unsafe { optional_string(client_name) }
            .unwrap_or_else(|| nayuta_client::DEFAULT_CLIENT_NAME.to_string());
        let config = ClientConfig {
            client_name: name,
            ..ClientConfig::default()
        };
        match Client::connect_or_spawn(config) {
            Ok(client) => Box::into_raw(Box::new(NayutaClient {
                client: Mutex::new(client),
            })),
            Err(error) => {
                tracing_error(&error.to_string());
                ptr::null_mut()
            }
        }
    })
}

/// Disconnects and releases the client. Safe with `NULL`.
#[no_mangle]
pub extern "C" fn nayuta_client_free(client: *mut NayutaClient) {
    catch((), || {
        if client.is_null() {
            return;
        }
        drop(unsafe { Box::from_raw(client) });
    });
}

/// Creates a session; returns `0` on failure.
#[no_mangle]
pub extern "C" fn nayuta_session_create(client: *mut NayutaClient) -> u64 {
    catch(0, || {
        let Some(client) = (unsafe { handle(client) }) else {
            return 0;
        };
        lock(client).create_session().unwrap_or(0)
    })
}

/// Destroys a session. Safe with `NULL` or with `0`.
#[no_mangle]
pub extern "C" fn nayuta_session_destroy(client: *mut NayutaClient, session_id: u64) {
    catch((), || {
        if session_id == 0 {
            return;
        }
        let Some(client) = (unsafe { handle(client) }) else {
            return;
        };
        let _ = lock(client).destroy_session(session_id);
    });
}

/// Sends one key press. `surrounding_context` / `surrounding_context_after` may be `NULL`.
#[no_mangle]
pub extern "C" fn nayuta_session_process_key(
    client: *mut NayutaClient,
    session_id: u64,
    key: NayutaKeyEvent,
    surrounding_context: *const c_char,
    surrounding_context_after: *const c_char,
) -> *mut NayutaUiUpdate {
    update_from(client, |client| {
        let Some(key) = key_event(&key) else {
            return Ok(UiUpdate::passthrough());
        };
        let context = unsafe { optional_string(surrounding_context) };
        let context_after = unsafe { optional_string(surrounding_context_after) };
        client.process_key(
            session_id,
            &key,
            context.as_deref(),
            context_after.as_deref(),
        )
    })
}

/// Fires the frontend live-conversion timer.
#[no_mangle]
pub extern "C" fn nayuta_session_trigger_live_convert(
    client: *mut NayutaClient,
    session_id: u64,
    surrounding_context: *const c_char,
    surrounding_context_after: *const c_char,
) -> *mut NayutaUiUpdate {
    update_from(client, |client| {
        let context = unsafe { optional_string(surrounding_context) };
        let context_after = unsafe { optional_string(surrounding_context_after) };
        client.trigger_live_convert(session_id, context.as_deref(), context_after.as_deref())
    })
}

/// Selects a candidate directly (mouse click).
#[no_mangle]
pub extern "C" fn nayuta_session_select_candidate(
    client: *mut NayutaClient,
    session_id: u64,
    index: usize,
    surrounding_context: *const c_char,
    surrounding_context_after: *const c_char,
) -> *mut NayutaUiUpdate {
    update_from(client, |client| {
        let context = unsafe { optional_string(surrounding_context) };
        let context_after = unsafe { optional_string(surrounding_context_after) };
        client.select_candidate(
            session_id,
            index,
            context.as_deref(),
            context_after.as_deref(),
        )
    })
}

/// Reports that the application lost focus.
#[no_mangle]
pub extern "C" fn nayuta_session_focus_out(
    client: *mut NayutaClient,
    session_id: u64,
) -> *mut NayutaUiUpdate {
    update_from(client, |client| client.focus_out(session_id))
}

/// Resets the session.
#[no_mangle]
pub extern "C" fn nayuta_session_reset(
    client: *mut NayutaClient,
    session_id: u64,
) -> *mut NayutaUiUpdate {
    update_from(client, |client| client.reset(session_id))
}

/// Switches the session's input mode (`Request::SetInputMode`).
///
/// The frontend owns the authoritative mode (on Windows the TSF open/close compartment); calling
/// this keeps the daemon in step so it stops composing keys in direct input.
#[no_mangle]
pub extern "C" fn nayuta_session_set_input_mode(
    client: *mut NayutaClient,
    session_id: u64,
    mode: NayutaInputMode,
) -> *mut NayutaUiUpdate {
    update_from(client, |client| {
        client.set_input_mode(session_id, proto_input_mode(mode))
    })
}

/// A [`Keymap`] snapshot, so a C++ frontend can ask this library what a key means without
/// reimplementing chord matching or reading `config.toml` behind the daemon's back.
pub struct NayutaKeymap {
    keymap: Keymap,
    exclusions: AppExclusions,
}

impl std::fmt::Debug for NayutaKeymap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NayutaKeymap")
            .field("bindings", &self.keymap.bindings.len())
            .field("exclusions", &self.exclusions.apps.len())
            .finish()
    }
}

/// Fetches the keymap the daemon currently has, or `NULL` when the daemon is unreachable.
///
/// The daemon owns this value (`NayutaConfig::keymap`); a frontend that caches the result and
/// re-fetches on reconnection stays in step with the settings app.
#[no_mangle]
pub extern "C" fn nayuta_client_keymap(client: *mut NayutaClient) -> *mut NayutaKeymap {
    catch(ptr::null_mut(), || {
        let Some(client) = (unsafe { handle(client) }) else {
            return ptr::null_mut();
        };
        match lock(client).get_config() {
            Ok(config) => {
                let config = config.sanitized();
                Box::into_raw(Box::new(NayutaKeymap {
                    keymap: config.keymap,
                    exclusions: config.exclusions,
                }))
            }
            Err(_) => ptr::null_mut(),
        }
    })
}

/// Frees a keymap returned by [`nayuta_client_keymap`]. Safe with `NULL`.
#[no_mangle]
pub extern "C" fn nayuta_keymap_free(keymap: *mut NayutaKeymap) {
    catch((), || {
        if !keymap.is_null() {
            drop(unsafe { Box::from_raw(keymap) });
        }
    });
}

/// Whether the user excluded the application named `process_name`, which may be `NULL`.
///
/// `path` is the executable's full path when the frontend can obtain it, or `NULL`. Matching rules
/// live in `nayuta_proto::exclusion`, so Windows and the Linux frontends cannot disagree about
/// whether `notepad.exe` is the same entry as `C:\Windows\System32\notepad.exe`.
///
/// Returns `false` for a `NULL` keymap or name: an unidentifiable host is not an excluded one.
#[no_mangle]
pub extern "C" fn nayuta_keymap_excludes_app(
    keymap: *const NayutaKeymap,
    process_name: *const std::os::raw::c_char,
    path: *const std::os::raw::c_char,
) -> bool {
    catch(false, || {
        let Some(keymap) = (unsafe { keymap.as_ref() }) else {
            return false;
        };
        let Some(name) = (unsafe { c_string(process_name) }) else {
            return false;
        };
        let path = unsafe { c_string(path) };
        keymap.exclusions.excludes(&name, path.as_deref())
    })
}

/// Reads a NUL-terminated UTF-8 string, or `None` for `NULL` or invalid UTF-8.
///
/// # Safety
///
/// `text` must be `NULL` or point at a NUL-terminated string.
unsafe fn c_string(text: *const std::os::raw::c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    unsafe { std::ffi::CStr::from_ptr(text) }
        .to_str()
        .ok()
        .map(std::string::ToString::to_string)
}

/// What `event` means as a mode key, given the frontend's current mode and composition state.
///
/// `open` is whether Japanese input is on; `composing` whether a preedit is on screen. Mirrors the
/// Windows TSF frontend, so both platforms resolve `Ctrl+Space` (and any user binding) identically.
#[no_mangle]
pub extern "C" fn nayuta_keymap_resolve(
    keymap: *const NayutaKeymap,
    event: *const NayutaKeyEvent,
    open: bool,
    composing: bool,
) -> NayutaModeAction {
    catch(NayutaModeAction::NayutaModeNone, || {
        if keymap.is_null() || event.is_null() {
            return NayutaModeAction::NayutaModeNone;
        }
        let (keymap, event) = (unsafe { &*keymap }, unsafe { &*event });
        let Some(key) = key_event(event) else {
            return NayutaModeAction::NayutaModeNone;
        };
        let Some(name) = KeyName::from_key_code(&key.code) else {
            return NayutaModeAction::NayutaModeNone;
        };
        let ctx = Ctx { open, composing };
        match keymap.keymap.resolve(name, key.modifiers, ctx) {
            Resolution::Pass => NayutaModeAction::NayutaModeNone,
            Resolution::Consume(Action::ToggleOpen) => NayutaModeAction::NayutaModeToggle,
            Resolution::Consume(Action::ToAlphanumeric) => {
                NayutaModeAction::NayutaModeAlphanumeric
            }
            Resolution::Consume(Action::ToHiragana | Action::ToHiraganaOnly) => {
                NayutaModeAction::NayutaModeHiragana
            }
        }
    })
}

/// Frees an update returned by this library. Safe with `NULL`.
#[no_mangle]
pub extern "C" fn nayuta_ui_update_free(update: *mut NayutaUiUpdate) {
    catch((), || {
        if update.is_null() {
            return;
        }
        let update = unsafe { Box::from_raw(update) };
        if !update.commit_text.is_null() {
            drop(unsafe { CString::from_raw(update.commit_text as *mut c_char) });
        }
        if !update.aux_text.is_null() {
            drop(unsafe { CString::from_raw(update.aux_text as *mut c_char) });
        }
        if !update.preedit.is_null() {
            unsafe {
                let spans = update.preedit as *mut NayutaPreeditSpan;
                let slice = ptr::slice_from_raw_parts_mut(spans, update.preedit_len);
                for span in (*slice).iter() {
                    if !span.text.is_null() {
                        drop(CString::from_raw(span.text as *mut c_char));
                    }
                }
                drop(Box::from_raw(slice));
            }
        }
        if !update.candidates.is_null() {
            unsafe {
                let items = update.candidates as *mut NayutaCandidateItem;
                let slice = ptr::slice_from_raw_parts_mut(items, update.candidates_len);
                for item in (*slice).iter() {
                    if !item.surface.is_null() {
                        drop(CString::from_raw(item.surface as *mut c_char));
                    }
                    if !item.annotation.is_null() {
                        drop(CString::from_raw(item.annotation as *mut c_char));
                    }
                }
                drop(Box::from_raw(slice));
            }
        }
    });
}

/// Reads the engine status reported by the daemon (part of the C ABI's diagnostics surface).
#[no_mangle]
pub extern "C" fn nayuta_client_status_code(client: *mut NayutaClient) -> u32 {
    catch(u32::MAX, || {
        let Some(client) = (unsafe { handle(client) }) else {
            return u32::MAX;
        };
        match lock(client).status() {
            Ok(status) => match status.engine_status {
                nayuta_proto::EngineStatus::Loading => 0,
                nayuta_proto::EngineStatus::Ready => 1,
                nayuta_proto::EngineStatus::Degraded => 2,
                nayuta_proto::EngineStatus::Failed => 3,
            },
            Err(_) => u32::MAX,
        }
    })
}
