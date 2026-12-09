//! End-to-end tests: daemon + client over a temporary Unix socket.
//!
//! The real-asset tests are skipped when the repository `assets/` symlink is missing.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use nayuta_client::{ClientConfig, ClientError, NayutaClient};
use nayuta_daemon::{DaemonConfig, DaemonError, DaemonHandle, DaemonServer};
use nayuta_proto::keymap::{Action, Binding, Chord, KeyName, Keymap};
use nayuta_proto::{EngineStatus, KeyCode, KeyEvent, Request, Response};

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

struct Fixture {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    data: PathBuf,
}

fn fixture(name: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join(format!("{name}.sock"));
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    Fixture {
        _dir: dir,
        socket,
        data,
    }
}

fn start(fixture: &Fixture) -> DaemonHandle {
    let config = DaemonConfig {
        socket: fixture.socket.to_string_lossy().into_owned(),
        assets: assets_dir(),
        data: Some(fixture.data.clone()),
        live_ms: 500,
        intra_threads: Some(2),
        ..DaemonConfig::default()
    };
    DaemonServer::bind(config).unwrap().spawn()
}

fn connect(endpoint: &str) -> NayutaClient {
    NayutaClient::connect(ClientConfig {
        endpoint: endpoint.to_string(),
        auto_spawn: false,
        ..ClientConfig::default()
    })
    .unwrap()
}

fn client(fixture: &Fixture) -> NayutaClient {
    connect(&fixture.socket.to_string_lossy())
}

fn wait_for_engine(client: &mut NayutaClient) -> nayuta_client::StatusInfo {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let status = client.status().unwrap();
        if status.engine_status != EngineStatus::Loading {
            return status;
        }
        assert!(Instant::now() < deadline, "engine never finished loading");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn daemon_binds_immediately_and_reports_loading_then_ready() {
    let Some(_assets) = assets_dir() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let fixture = fixture("loading");

    let started = Instant::now();
    let handle = start(&fixture);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "bind must not wait for the engine"
    );
    #[cfg(unix)]
    assert!(fixture.socket.exists(), "socket is bound before loading");

    let mut client = client(&fixture);
    let hello = client.hello_info();
    assert_eq!(hello.protocol_version, nayuta_proto::PROTOCOL_VERSION);
    assert_eq!(hello.daemon_pid, std::process::id());

    let status = wait_for_engine(&mut client);
    assert_eq!(status.engine_status, EngineStatus::Ready);
    assert!(status.has_scorer, "the real scorer should load");

    handle.shutdown();
    handle.join();
}

#[test]
fn real_conversion_live_converts_and_commits_over_the_socket() {
    let Some(assets) = assets_dir() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let fixture = fixture("convert");
    let handle = start(&fixture);
    let mut client = client(&fixture);
    let status = wait_for_engine(&mut client);
    assert!(status.engine_status.is_usable());

    // Online learning is opt-in (Android v0.2.23 parity): turn it on through a live config
    // update so the commit below is expected to train the thin layer.
    let mut config = client.get_config().unwrap();
    config.online_learning = true;
    client.set_config(&config).unwrap();

    let session = client.create_session().unwrap();
    assert!(session > 0);

    let mut update = client.process_key(session, &KeyEvent::ch('k'), None, None).unwrap();
    assert!(update.handled);
    update = client.process_key(session, &KeyEvent::ch('y'), None, None).unwrap();
    assert_eq!(update.live_convert_after_ms, None);
    update = client.process_key(session, &KeyEvent::ch('o'), None, None).unwrap();
    assert_eq!(update.preedit[0].text, "きょ");
    update = client.process_key(session, &KeyEvent::ch('u'), None, None).unwrap();
    assert_eq!(update.live_convert_after_ms, Some(500));
    assert_eq!(update.preedit.len(), 1);
    assert_eq!(update.preedit[0].text, "きょう");

    // The frontend timer fires: live conversion replaces the reading with a converted word.
    let live = client
        .trigger_live_convert(session, Some(""), None)
        .unwrap();
    assert!(live.handled);
    let converted: String = live.preedit.iter().map(|span| span.text.as_str()).collect();
    assert!(!converted.is_empty());
    assert_ne!(converted, "きょう", "live conversion should change the text");
    assert!(live.candidates.is_none());

    // Space enters segment conversion, Enter commits and learns.
    let update = client
        .process_key(session, &KeyEvent::plain(KeyCode::Space), None, None)
        .unwrap();
    assert!(update.candidates.is_some(), "candidate window in segment mode");
    let update = client
        .process_key(session, &KeyEvent::plain(KeyCode::Enter), None, None)
        .unwrap();
    assert_eq!(update.commit_text.as_deref(), Some(converted.as_str()));
    assert!(update.preedit.is_empty());

    let status = client.status().unwrap();
    let supports_online = nayuta_engine::CharVocab::open(assets.join("model/vocab.txt"))
        .ok()
        .and_then(|v| {
            nayuta_engine::BertScorer::load(assets.join("model/scorer.onnx"), v, Some(1)).ok()
        })
        .is_some_and(|s| s.supports_online_learning());
    if supports_online {
        assert!(status.online_updates > 0, "commit must feed the online learner");
    } else {
        assert_eq!(status.online_updates, 0);
    }

    client.destroy_session(session).unwrap();
    handle.shutdown();
    handle.join();
}

#[test]
fn shutdown_removes_the_socket_and_rejects_unknown_sessions() {
    let fixture = fixture("shutdown");
    let handle = start(&fixture);
    let mut client = client(&fixture);

    let session = client.create_session().unwrap();
    let response = client
        .send(&Request::ProcessKey {
            session_id: session + 999,
            key: KeyEvent::ch('a'),
            surrounding_context: None,
            surrounding_context_after: None,
        })
        .unwrap();
    assert!(matches!(response, Response::Error { .. }));

    client.shutdown().unwrap();
    handle.join();
    #[cfg(unix)]
    assert!(!fixture.socket.exists(), "socket file removed on shutdown");

    let error = NayutaClient::connect(ClientConfig {
        endpoint: fixture.socket.to_string_lossy().into_owned(),
        auto_spawn: false,
        ..ClientConfig::default()
    })
    .unwrap_err();
    assert!(matches!(error, ClientError::Connect { .. }));
}

#[test]
fn a_second_daemon_on_the_same_socket_refuses_to_bind() {
    let fixture = fixture("single-instance");
    let handle = start(&fixture);

    let config = DaemonConfig {
        socket: fixture.socket.to_string_lossy().into_owned(),
        assets: None,
        data: Some(fixture.data.clone()),
        live_ms: 500,
        intra_threads: None,
        ..DaemonConfig::default()
    };
    let error = DaemonServer::bind(config).unwrap_err();
    assert!(matches!(error, DaemonError::AlreadyRunning(_)), "{error}");

    handle.shutdown();
    handle.join();
}

#[test]
fn a_stale_socket_file_is_replaced() {
    let fixture = fixture("stale");
    // A regular file at the endpoint path pretends to be a socket left behind by a crash.
    std::fs::write(&fixture.socket, b"stale").unwrap();

    let handle = start(&fixture);
    let mut client = client(&fixture);
    assert!(client.status().is_ok());

    handle.shutdown();
    handle.join();
}

#[test]
fn user_dictionary_round_trips_through_the_daemon() {
    let Some(_assets) = assets_dir() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let fixture = fixture("user-dict");
    let handle = start(&fixture);
    let mut client = client(&fixture);
    wait_for_engine(&mut client);

    assert!(matches!(
        client.user_dict_add("きょう", "今日").unwrap(),
        Response::Ok
    ));
    assert!(matches!(
        client.user_dict_remove("きょう", "今日").unwrap(),
        Response::Ok
    ));
    assert!(matches!(
        client.user_dict_add("きょう", "今日").unwrap(),
        Response::Ok
    ));
    let entries = client.user_dict_list().unwrap();
    assert!(entries.iter().any(|(reading, surface)| {
        reading == "きょう" && surface == "今日"
    }));
    let exported = client.user_dict_export().unwrap();
    assert!(exported.contains("きょう\t今日"));
    client.user_dict_clear().unwrap();
    assert!(client.user_dict_list().unwrap().is_empty());
    assert_eq!(client.user_dict_import(&exported).unwrap(), 1);
    assert_eq!(client.user_dict_list().unwrap().len(), 1);
    assert!(fixture.data.join("user_dict.tsv").is_file());

    let learner_json = client.learning_export().unwrap();
    assert_eq!(client.learning_import(&learner_json).unwrap(), 0);

    handle.shutdown();
    handle.join();
}

#[test]
fn concurrent_clients_are_served_on_their_own_sessions() {
    let fixture = fixture("concurrent");
    let handle = start(&fixture);
    let endpoint = fixture.socket.to_string_lossy().into_owned();

    let mut threads = Vec::new();
    for _ in 0..4 {
        let endpoint = endpoint.clone();
        threads.push(std::thread::spawn(move || {
            let mut client = NayutaClient::connect(ClientConfig {
                endpoint,
                auto_spawn: false,
                ..ClientConfig::default()
            })
            .unwrap();
            let session = client.create_session().unwrap();
            let update = client
                .process_key(session, &KeyEvent::ch('a'), None, None)
                .unwrap();
            assert!(update.handled);
            assert_eq!(update.preedit[0].text, "あ");
            client.destroy_session(session).unwrap();
            client.status().unwrap().engine_status
        }));
    }
    for thread in threads {
        let status = thread.join().unwrap();
        assert!(matches!(
            status,
            EngineStatus::Loading | EngineStatus::Ready | EngineStatus::Degraded | EngineStatus::Failed
        ));
    }

    handle.shutdown();
    handle.join();
}

#[test]
fn client_auto_spawns_the_daemon_binary() {
    let fixture = fixture("auto-spawn");
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_nayuta-daemon"));

    let mut client = NayutaClient::connect_or_spawn(ClientConfig {
        endpoint: fixture.socket.to_string_lossy().into_owned(),
        auto_spawn: true,
        daemon_bin: Some(binary),
        ..ClientConfig::default()
    })
    .expect("daemon should be spawned and answer Hello");

    assert!(client.status().is_ok());
    #[cfg(unix)]
    assert!(fixture.socket.exists());
    client.shutdown().unwrap();

    // The daemon must disappear on its own.
    let endpoint = fixture.socket.to_string_lossy().into_owned();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        #[cfg(unix)]
        let gone = !fixture.socket.exists();
        #[cfg(not(unix))]
        let gone = NayutaClient::connect(ClientConfig {
            endpoint: endpoint.clone(),
            auto_spawn: false,
            timeout: Duration::from_millis(100),
            ..ClientConfig::default()
        })
        .is_err();
        if gone {
            break;
        }
        assert!(Instant::now() < deadline, "spawned daemon did not shut down");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = endpoint;
}

#[cfg(unix)]
#[test]
fn socket_inside_a_preexisting_directory_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    // The socket sits directly in a pre-existing directory (like `/tmp/nayuta-test.sock`).
    let socket = dir.path().join("preexisting.sock");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // Deliberately lax: a `chmod 0700` on the parent would be observable.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let before = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(before, 0o755);

    let handle = DaemonServer::bind(DaemonConfig {
        socket: socket.to_string_lossy().into_owned(),
        assets: None,
        data: Some(data),
        live_ms: 500,
        intra_threads: None,
        ..DaemonConfig::default()
    })
    .unwrap()
    .spawn();

    let after = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(after, before, "a pre-existing directory must not be chmod-ed");

    let mut client = connect(&socket.to_string_lossy());
    assert!(client.status().is_ok());
    handle.shutdown();
    handle.join();
}

#[cfg(unix)]
#[test]
fn socket_directly_in_the_system_temp_dir_binds() {
    use std::os::unix::fs::PermissionsExt;

    let socket = std::env::temp_dir().join(format!("nayuta-perm-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let data = tempfile::tempdir().unwrap();
    let mode_before = std::fs::metadata(std::env::temp_dir())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;

    // `chmod 0700` on a shared parent such as /tmp fails with EPERM: binding must still work.
    let handle = DaemonServer::bind(DaemonConfig {
        socket: socket.to_string_lossy().into_owned(),
        assets: None,
        data: Some(data.path().to_path_buf()),
        live_ms: 500,
        intra_threads: None,
        ..DaemonConfig::default()
    })
    .expect("binding directly under the temp dir must not fail")
    .spawn();
    assert!(socket.exists());

    let mode_after = std::fs::metadata(std::env::temp_dir())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode_before, mode_after, "the shared temp dir keeps its mode");

    let mut client = connect(&socket.to_string_lossy());
    assert!(client.status().is_ok());

    handle.shutdown();
    handle.join();
    assert!(!socket.exists(), "the socket file is removed on shutdown");
}

#[test]
fn config_persists_to_toml_and_updates_active_sessions_live() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cfg.sock");
    let data = dir.path().join("data");
    let config_path = dir.path().join("config.toml");

    let Some(assets) = assets_dir() else {
        eprintln!("skipping: assets not available");
        return;
    };
    let handle = DaemonServer::bind(DaemonConfig {
        socket: socket.to_string_lossy().into_owned(),
        assets: Some(assets),
        data: Some(data),
        config_path: config_path.clone(),
        ..DaemonConfig::default()
    })
    .unwrap()
    .spawn();

    let mut client = connect(&socket.to_string_lossy());
    wait_for_engine(&mut client);

    let session = client.create_session().unwrap();
    let u = client.process_key(session, &KeyEvent::ch('a'), None, None).unwrap();
    assert_eq!(u.live_convert_after_ms, Some(500));
    client.reset(session).unwrap();

    // Update live config via IPC: disable live conversion, disable shift_latin, set candidates mode.
    let mut cfg = client.get_config().unwrap();
    cfg.live_conversion = false;
    cfg.live_conversion_ms = 750;
    cfg.shift_latin = false;
    cfg.auto_english = nayuta_proto::AutoEnglishConfig::Candidates;
    cfg.auto_return_to_japanese = false;
    cfg.online_learning = false;
    cfg.intra_threads = 4;
    let saved = client.set_config(&cfg).unwrap();
    assert_eq!(saved, cfg);

    // Must be persisted on disk and reload cleanly.
    assert!(config_path.exists());
    let reloaded = nayuta_daemon::load_config_file(&config_path);
    assert_eq!(reloaded, cfg);

    // Already-open session reflects the new config immediately without recreating it.
    let u2 = client.process_key(session, &KeyEvent::ch('a'), None, None).unwrap();
    assert_eq!(u2.live_convert_after_ms, None);
    client.reset(session).unwrap();

    // Custom English words round-trip and reload immediately.
    assert_eq!(client.english_words_get().unwrap(), "");
    client.english_words_set("# custom\nmycustomtool\n").unwrap();
    assert!(client
        .english_words_get()
        .unwrap()
        .contains("mycustomtool"));

    // Reset learning succeeds cleanly.
    client.reset_learning().unwrap();

    client.destroy_session(session).unwrap();
    handle.shutdown();
    handle.join();
}

#[test]
fn keymap_survives_a_set_config_round_trip_and_drops_reserved_chords() {
    // P2: the TSF frontend never reads `config.toml` (an AppContainer host cannot see it) and
    // fetches `Keymap` from this daemon instead, so the daemon's sanitisation is what the user
    // actually ends up with. This pins the wire round trip and the repair rules.
    let fixture = fixture("keymap");
    let config_path = fixture._dir.path().join("config.toml");
    let handle = DaemonServer::bind(DaemonConfig {
        socket: fixture.socket.to_string_lossy().into_owned(),
        data: Some(fixture.data.clone()),
        config_path: config_path.clone(),
        ..DaemonConfig::default()
    })
    .unwrap()
    .spawn();

    let mut client = connect(&fixture.socket.to_string_lossy());
    assert!(client.status().is_ok());

    // The default keymap reaches the frontend unchanged: 半角/全角, Alt+`, 英数, かな.
    let initial = client.get_config().unwrap();
    assert_eq!(initial.keymap, Keymap::default());
    assert_eq!(initial.keymap.bindings.len(), 4);

    // Adding Ctrl+Space is allowed; Ctrl+C is not (it would steal the host application's copy).
    let mut config = initial.clone();
    config.keymap.bindings.insert(
        0,
        Binding {
            chord: Chord::ctrl(KeyName::Space),
            action: Action::ToggleOpen,
        },
    );
    config.keymap.bindings.push(Binding {
        chord: Chord::ctrl(KeyName::Char('c')),
        action: Action::ToggleOpen,
    });
    client.set_config(&config).unwrap();

    let saved = client.get_config().unwrap();
    assert_eq!(
        saved.keymap.bindings.len(),
        5,
        "Ctrl+C must be dropped, Ctrl+Space kept"
    );
    assert_eq!(saved.keymap.bindings[0].chord, Chord::ctrl(KeyName::Space));
    assert!(
        saved
            .keymap
            .lookup(
                KeyName::Space,
                nayuta_proto::Modifiers {
                    ctrl: true,
                    ..nayuta_proto::Modifiers::none()
                }
            )
            .is_some(),
        "the fetched keymap must resolve Ctrl+Space"
    );

    // ...and it is on disk, so a daemon restart serves the same bindings.
    let reloaded = nayuta_daemon::load_config_file(&config_path);
    assert_eq!(reloaded.keymap, saved.keymap);

    handle.shutdown();
    handle.join();
}
