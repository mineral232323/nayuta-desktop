//! C ABI tests: round-trip against an in-process daemon, null safety, clean free, and header
//! compilation.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nayuta_client_ffi::{
    nayuta_client_free, nayuta_client_keymap, nayuta_client_new, nayuta_client_status_code,
    nayuta_keymap_free, nayuta_keymap_resolve, nayuta_session_create, nayuta_session_destroy,
    nayuta_session_focus_out, nayuta_session_process_key, nayuta_session_reset,
    nayuta_session_select_candidate, nayuta_session_set_input_mode,
    nayuta_session_trigger_live_convert, nayuta_ui_update_free, NayutaClient, NayutaInputMode,
    NayutaKeyCode, NayutaKeyEvent, NayutaModeAction, NayutaPreeditStyle, NayutaUiUpdate,
};
use nayuta_daemon::{DaemonConfig, DaemonHandle, DaemonServer};
use nayuta_proto::SOCKET_ENV;

/// `NAYUTA_SOCKET_PATH` is process-global; serialise the tests that touch it.
static ENV_LOCK: Mutex<()> = Mutex::new(());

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

/// Everything a frontend can read from an update, copied out before freeing it.
#[derive(Debug, Default)]
struct Snapshot {
    ok: bool,
    handled: bool,
    commit_text: Option<String>,
    aux_text: Option<String>,
    preedit: Vec<(String, NayutaPreeditStyle)>,
    candidates: Vec<String>,
    candidate_cursor: usize,
    candidate_page_size: usize,
    live_after_ms: Option<u32>,
}

fn take_update(update: *mut NayutaUiUpdate) -> Snapshot {
    assert!(!update.is_null(), "the FFI always returns an update");
    let snapshot = unsafe { read_update(update) };
    nayuta_ui_update_free(update);
    snapshot
}

unsafe fn read_update(update: *mut NayutaUiUpdate) -> Snapshot {
    let update = &*update;
    let text = |ptr: *const c_char| -> Option<String> {
        if ptr.is_null() {
            None
        } else {
            Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
        }
    };
    let mut preedit = Vec::new();
    if !update.preedit.is_null() {
        for span in std::slice::from_raw_parts(update.preedit, update.preedit_len) {
            preedit.push((
                text(span.text).unwrap_or_default(),
                span.style,
            ));
        }
    }
    let mut candidates = Vec::new();
    if !update.candidates.is_null() {
        for item in std::slice::from_raw_parts(update.candidates, update.candidates_len) {
            candidates.push(text(item.surface).unwrap_or_default());
        }
    }
    Snapshot {
        ok: update.ok,
        handled: update.handled,
        commit_text: text(update.commit_text),
        aux_text: text(update.aux_text),
        preedit,
        candidates,
        candidate_cursor: update.candidate_cursor,
        candidate_page_size: update.candidate_page_size,
        live_after_ms: if update.has_live_timer {
            Some(update.live_convert_after_ms)
        } else {
            None
        },
    }
}

fn char_key(c: char) -> NayutaKeyEvent {
    NayutaKeyEvent {
        code: NayutaKeyCode::NayutaKeyChar,
        unicode_char: c as u32,
        shift: false,
        ctrl: false,
        alt: false,
        super_key: false,
    }
}

fn code_key(code: NayutaKeyCode) -> NayutaKeyEvent {
    NayutaKeyEvent {
        code,
        unicode_char: 0,
        shift: false,
        ctrl: false,
        alt: false,
        super_key: false,
    }
}

fn take_down(handle: DaemonHandle) {
    handle.shutdown();
    handle.join();
}

#[test]
fn c_abi_round_trip_and_clean_free() {
    let Some(assets) = assets_dir() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ffi.sock");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var(SOCKET_ENV, &socket);

    let handle = DaemonServer::bind(DaemonConfig {
        socket: socket.to_string_lossy().into_owned(),
        assets: Some(assets),
        data: Some(data),
        live_ms: 500,
        intra_threads: Some(1),
        ..DaemonConfig::default()
    })
    .unwrap()
    .spawn();

    // A NULL client name must be accepted.
    let client: *mut NayutaClient = nayuta_client_new(ptr::null());
    assert!(!client.is_null(), "client should connect to the in-process daemon");

    // Wait until the background engine load finishes (0 = Loading).
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        let code = nayuta_client_status_code(client);
        assert_ne!(code, u32::MAX, "status request failed");
        if code != 0 {
            break code;
        }
        assert!(Instant::now() < deadline, "engine never finished loading");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(status == 1 || status == 2, "unexpected engine status {status}");

    let session = nayuta_session_create(client);
    assert_ne!(session, 0);

    // Type "kyou" through the C ABI. The right context mirrors what a frontend reads after the
    // cursor.
    let context = CString::new("こんにちは").unwrap();
    let context_after = CString::new("です。").unwrap();
    let mut snapshot = Snapshot::default();
    for c in "kyou".chars() {
        snapshot = take_update(nayuta_session_process_key(
            client,
            session,
            char_key(c),
            context.as_ptr(),
            context_after.as_ptr(),
        ));
        assert!(snapshot.ok);
        assert!(snapshot.handled);
    }
    assert_eq!(snapshot.preedit.len(), 1);
    assert_eq!(snapshot.preedit[0].0, "きょう");
    assert_eq!(snapshot.preedit[0].1, NayutaPreeditStyle::NayutaPreeditUnderline);
    assert_eq!(snapshot.live_after_ms, Some(500));
    assert!(snapshot.commit_text.is_none());

    // Frontend timer fires.
    let snapshot = take_update(nayuta_session_trigger_live_convert(
        client,
        session,
        context.as_ptr(),
        context_after.as_ptr(),
    ));
    assert!(snapshot.ok);
    let converted: String = snapshot.preedit.iter().map(|(text, _)| text.as_str()).collect();
    assert!(!converted.is_empty());
    assert_ne!(converted, "きょう", "live conversion should convert");
    assert!(snapshot.aux_text.is_none(), "no warning while the engine is usable");

    // Space shows the candidate window, Enter commits.
    let snapshot = take_update(nayuta_session_process_key(
        client,
        session,
        code_key(NayutaKeyCode::NayutaKeySpace),
        ptr::null(),
        ptr::null(),
    ));
    assert!(snapshot.ok);
    let candidates = snapshot.candidates;
    assert!(!candidates.is_empty(), "segment conversion lists candidates");
    assert_eq!(snapshot.candidate_page_size, 9);
    assert_eq!(snapshot.candidate_cursor, 0, "the first candidate starts selected");

    // Direct selection with index 0 must produce a commit.
    let snapshot = take_update(nayuta_session_select_candidate(
        client,
        session,
        0,
        ptr::null(),
        ptr::null(),
    ));
    assert!(snapshot.ok);
    assert!(snapshot.commit_text.is_some());

    // FocusOut and Reset are safe and clear the preedit.
    let snapshot = take_update(nayuta_session_focus_out(client, session));
    assert!(snapshot.ok);
    assert!(snapshot.preedit.is_empty());
    let snapshot = take_update(nayuta_session_reset(client, session));
    assert!(snapshot.ok);
    assert!(snapshot.preedit.is_empty());

    // Commit a second sentence through Enter to exercise the commit + learn path.
    for c in "kyou".chars() {
        take_update(nayuta_session_process_key(
            client,
            session,
            char_key(c),
            ptr::null(),
            ptr::null(),
        ));
    }
    let snapshot = take_update(nayuta_session_process_key(
        client,
        session,
        code_key(NayutaKeyCode::NayutaKeyEnter),
        ptr::null(),
        ptr::null(),
    ));
    assert_eq!(snapshot.commit_text.as_deref(), Some("きょう"));

    nayuta_session_destroy(client, session);
    nayuta_client_free(client);
    std::env::remove_var(SOCKET_ENV);
    take_down(handle);
}

#[test]
fn null_and_invalid_inputs_are_safe() {
    let _guard = ENV_LOCK.lock().unwrap();

    // Destroying, freeing and querying NULL is a no-op.
    nayuta_client_free(ptr::null_mut());
    nayuta_session_destroy(ptr::null_mut(), 0);
    nayuta_session_destroy(ptr::null_mut(), 7);
    nayuta_ui_update_free(ptr::null_mut());
    assert_eq!(nayuta_session_create(ptr::null_mut()), 0);
    assert_eq!(nayuta_client_status_code(ptr::null_mut()), u32::MAX);

    // Every update-returning entry point reports failure instead of crashing.
    let key = char_key('a');
    for update in [
        nayuta_session_process_key(ptr::null_mut(), 1, key, ptr::null(), ptr::null()),
        nayuta_session_trigger_live_convert(ptr::null_mut(), 1, ptr::null(), ptr::null()),
        nayuta_session_select_candidate(ptr::null_mut(), 1, 0, ptr::null(), ptr::null()),
        nayuta_session_focus_out(ptr::null_mut(), 1),
        nayuta_session_reset(ptr::null_mut(), 1),
    ] {
        let snapshot = take_update(update);
        assert!(!snapshot.ok, "failed requests must set ok = false");
        assert!(!snapshot.handled);
    }

    // An invalid UTF-32 scalar is not a key the daemon can handle.
    let client: *mut NayutaClient = ptr::null_mut();
    let mut invalid = char_key('a');
    invalid.unicode_char = 0x110000;
    let snapshot = take_update(nayuta_session_process_key(
        client,
        1,
        invalid,
        ptr::null(),
        ptr::null(),
    ));
    assert!(!snapshot.ok);
}

/// Unix only: the check drives `cc`/`c++` with Linux library names, which `windows-latest` MSVC
/// runners do not provide. The FFI round-trip and null-safety tests still run everywhere.
#[cfg(unix)]
#[test]
fn generated_header_compiles_as_c_and_cpp() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let header_dir = manifest.join("include");
    let smoke = manifest.join("tests/c/smoke.c");
    let header_path = header_dir.join("nayuta_client.h");
    assert!(header_path.is_file());
    assert!(smoke.is_file());

    // C11 consumers (ibus and the plain C tests).
    let c = std::process::Command::new("cc")
        .arg("-fsyntax-only")
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-I")
        .arg(&header_dir)
        .arg(&smoke)
        .output()
        .expect("cc should be available for the C ABI smoke test");
    assert!(
        c.status.success(),
        "cc failed: {}",
        String::from_utf8_lossy(&c.stderr)
    );

    // C++20 consumers (frontends/fcitx5, frontends/windows): the header must carry the
    // `extern "C"` guard so the Rust symbols are not mangled.
    let cpp = std::process::Command::new("c++")
        .arg("-fsyntax-only")
        .arg("-std=c++20")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-I")
        .arg(&header_dir)
        .arg(&smoke)
        .output()
        .expect("c++ should be available for the C++ ABI smoke test");
    assert!(
        cpp.status.success(),
        "c++ failed: {}",
        String::from_utf8_lossy(&cpp.stderr)
    );

    let header = std::fs::read_to_string(&header_path).unwrap();
    assert!(
        header.contains("#ifdef __cplusplus") && header.contains("extern \"C\" {"),
        "the header must guard its declarations with extern \"C\""
    );

    // When the static library is available, link the same smoke test against it (once as C, once
    // as C++) and run it. Both runs are inert: the endpoint points nowhere and spawning is
    // refused, so every call returns a failure that the program accepts.
    let profile_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(|deps| deps.parent())
        .map(|dir| dir.to_path_buf());
    if let Some(profile_dir) = profile_dir {
        let static_lib = profile_dir.join("libnayuta_client_ffi.a");
        if static_lib.is_file() {
            for (compiler, std_flag, binary_name) in [
                ("cc", "-std=c11", "nayuta_c_smoke"),
                ("c++", "-std=c++20", "nayuta_cpp_smoke"),
            ] {
                let binary = std::env::temp_dir().join(binary_name);
                let link = std::process::Command::new(compiler)
                    .arg(std_flag)
                    .arg("-I")
                    .arg(&header_dir)
                    .arg(&smoke)
                    .arg(&static_lib)
                    .arg("-o")
                    .arg(&binary)
                    .args(["-lpthread", "-ldl", "-lm"])
                    .output()
                    .unwrap_or_else(|error| panic!("{compiler} should be available: {error}"));
                assert!(
                    link.status.success(),
                    "{compiler} failed to link: {}",
                    String::from_utf8_lossy(&link.stderr)
                );
                let run = std::process::Command::new(&binary)
                    .env(
                        "NAYUTA_SOCKET_PATH",
                        std::env::temp_dir().join("nayuta-c-smoke.sock"),
                    )
                    .env("NAYUTA_DAEMON_BIN", "/nonexistent/nayuta-daemon")
                    .output()
                    .expect("the linked smoke test should run");
                assert!(
                    run.status.success(),
                    "{compiler} smoke test failed: {}",
                    String::from_utf8_lossy(&run.stderr)
                );
                let _ = std::fs::remove_file(&binary);
            }
        }
    }

    for symbol in [
        "nayuta_client_new",
        "nayuta_client_free",
        "nayuta_session_create",
        "nayuta_session_destroy",
        "nayuta_session_process_key",
        "nayuta_session_trigger_live_convert",
        "nayuta_session_select_candidate",
        "nayuta_session_focus_out",
        "nayuta_session_reset",
        "nayuta_ui_update_free",
        "NAYUTA_KEY_CHAR",
        "NAYUTA_PREEDIT_AMBIGUOUS",
    ] {
        assert!(header.contains(symbol), "header is missing {symbol}");
    }
}

#[test]
fn keymap_and_input_mode_reach_a_cpp_frontend() {
    // fcitx5 asks this library what a key means instead of matching chords itself, so the C shape
    // of the keymap and of `SetInputMode` is part of the frontend contract.
    let Some(assets) = assets_dir() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("keymap-ffi.sock");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var(SOCKET_ENV, &socket);

    let handle = DaemonServer::bind(DaemonConfig {
        socket: socket.to_string_lossy().into_owned(),
        assets: Some(assets),
        data: Some(data),
        intra_threads: Some(1),
        ..DaemonConfig::default()
    })
    .unwrap()
    .spawn();

    let name = CString::new("ffi-keymap").unwrap();
    let client = nayuta_client_new(name.as_ptr());
    assert!(!client.is_null());

    let keymap = nayuta_client_keymap(client);
    assert!(!keymap.is_null(), "a connected client hands out the keymap");

    // Default keymap: 半角/全角 toggles, 英数 closes, かな opens, Ctrl+Space is unbound.
    let half_width = code_key(NayutaKeyCode::NayutaKeyHiraganaKatakana);
    assert_eq!(
        nayuta_keymap_resolve(keymap, &half_width, true, false),
        NayutaModeAction::NayutaModeToggle
    );
    let eisu = code_key(NayutaKeyCode::NayutaKeyEisu);
    assert_eq!(
        nayuta_keymap_resolve(keymap, &eisu, true, false),
        NayutaModeAction::NayutaModeAlphanumeric
    );
    let kana = code_key(NayutaKeyCode::NayutaKeyMuhenkan);
    assert_eq!(
        nayuta_keymap_resolve(keymap, &kana, true, false),
        NayutaModeAction::NayutaModeNone,
        "無変換 is cancelled, not a mode key"
    );
    let mut space = code_key(NayutaKeyCode::NayutaKeySpace);
    space.ctrl = true;
    assert_eq!(
        nayuta_keymap_resolve(keymap, &space, true, false),
        NayutaModeAction::NayutaModeNone,
        "Ctrl+Space is deliberately unbound by default"
    );
    // Plain typing is never a mode key.
    assert_eq!(
        nayuta_keymap_resolve(keymap, &char_key('a'), true, false),
        NayutaModeAction::NayutaModeNone
    );
    // NULL keymap / NULL event are safe and mean "not a mode key".
    assert_eq!(
        nayuta_keymap_resolve(ptr::null(), &half_width, true, false),
        NayutaModeAction::NayutaModeNone
    );
    assert_eq!(
        nayuta_keymap_resolve(keymap, ptr::null(), true, false),
        NayutaModeAction::NayutaModeNone
    );
    nayuta_keymap_free(keymap);
    nayuta_keymap_free(ptr::null_mut());

    // SetInputMode: Japanese typing composes, direct input passes everything through, and the
    // switch commits whatever was being composed.
    let session = nayuta_session_create(client);
    assert_ne!(session, 0);
    let mut update = take_update(nayuta_session_process_key(
        client,
        session,
        char_key('k'),
        ptr::null(),
        ptr::null(),
    ));
    assert!(update.handled && !update.preedit.is_empty());

    update = take_update(nayuta_session_set_input_mode(
        client,
        session,
        NayutaInputMode::NayutaInputAlphanumeric,
    ));
    assert!(update.ok);
    assert!(update.handled);
    assert!(
        update.commit_text.is_some(),
        "the pending reading is committed, not dropped"
    );

    update = take_update(nayuta_session_process_key(
        client,
        session,
        char_key('k'),
        ptr::null(),
        ptr::null(),
    ));
    assert!(!update.handled, "direct input belongs to the application");
    assert!(update.preedit.is_empty());

    update = take_update(nayuta_session_set_input_mode(
        client,
        session,
        NayutaInputMode::NayutaInputHiragana,
    ));
    assert!(update.ok);
    update = take_update(nayuta_session_process_key(
        client,
        session,
        char_key('k'),
        ptr::null(),
        ptr::null(),
    ));
    assert!(update.handled, "Japanese input composes again");

    nayuta_session_destroy(client, session);
    nayuta_client_free(client);
    take_down(handle);
}
