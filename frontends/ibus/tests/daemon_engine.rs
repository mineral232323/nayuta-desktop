//! End-to-end test: the IBus handler driving a real `nayuta-daemon` over a temporary socket.
//!
//! No `ibus-daemon` is involved: [`EngineHandler`] is the exact code the D-Bus engine object
//! calls, and [`RecordingSink`] collects the signals the engine would emit. The daemon and the
//! real `assets/` are used, so romaji composition, live conversion, the candidate window and the
//! final commit are all real.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_ibus::events::{EngineEvent, RecordingSink};
use nayuta_ibus::handler::EngineHandler;
use nayuta_ibus::keysym::key::{
    RETURN, SPACE,
};
use nayuta_ibus::DaemonBackend;

/// Locates the repository `assets/` directory, or `None` when the asset symlink is absent.
fn assets_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("NAYUTA_ASSETS_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    if let Some(manifest) = std::env::var_os("CARGO_MANIFEST_DIR") {
        candidates.push(Path::new(&manifest).join("../../assets"));
    }
    for relative in ["assets", "../../assets", "../../../assets"] {
        candidates.push(PathBuf::from(relative));
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("dict/lexicon.ndict").is_file())
}

/// Path of the `nayuta-daemon` binary built next to the test binaries.
fn daemon_binary() -> PathBuf {
    let engine = PathBuf::from(env!("CARGO_BIN_EXE_ibus-engine-nayuta"));
    engine
        .parent()
        .expect("the engine binary lives in a directory")
        .join("nayuta-daemon")
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Option<Self> {
        let assets = assets_dir()?;
        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("nayuta.sock");
        let child = Command::new(daemon_binary())
            .arg("--socket")
            .arg(&socket)
            .arg("--assets")
            .arg(&assets)
            .arg("--data")
            .arg(dir.path().join("data"))
            .arg("--live-ms")
            .arg("500")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("nayuta-daemon starts");
        Some(Daemon {
            child,
            socket,
            _dir: dir,
        })
    }

    fn endpoint(&self) -> String {
        self.socket.to_string_lossy().into_owned()
    }

    fn wait_until_usable(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Ok(mut client) = NayutaClient::connect(ClientConfig {
                endpoint: self.endpoint(),
                auto_spawn: false,
                ..ClientConfig::default()
            }) {
                if let Ok(status) = client.status() {
                    if status.engine_status.is_usable() {
                        return true;
                    }
                }
            }
            if Instant::now() >= deadline {
                eprintln!("nayuta-daemon never became usable");
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn compose_live_convert_and_commit_through_the_engine_handler() {
    let Some(daemon) = Daemon::start() else {
        eprintln!("skipping: assets not available");
        return;
    };
    assert!(
        daemon.wait_until_usable(),
        "the daemon must become usable for this test"
    );

    let backend = DaemonBackend::for_socket(Some(&daemon.endpoint()));
    let mut handler = EngineHandler::new(backend, RecordingSink::new());

    // "kyou" in romaji becomes きょう and arms the live-conversion timer.
    for keyval in *b"kyou" {
        assert!(
            handler.process_keyval(u32::from(keyval), 0),
            "romaji key {} must be consumed",
            char::from(keyval)
        );
    }
    let live_request = handler
        .live_request()
        .expect("composing arms the live-conversion timer");
    assert!(live_request.after_ms > 0);

    let events = handler.sink_mut().take();
    let composing_text = preedit_text(&events).expect("a preedit event");
    assert_eq!(composing_text, "きょう");

    // The timer fires: the daemon replaces the reading with the converted word.
    assert!(handler.on_live_timer(live_request.generation));
    let events = handler.sink_mut().take();
    let live_text = preedit_text(&events).expect("live conversion produces a preedit");
    assert_ne!(live_text, "きょう", "live conversion must change the text");

    // Space opens the candidate window for the converted reading.
    assert!(handler.process_keyval(SPACE, 0));
    let events = handler.sink_mut().take();
    let table = lookup_table(&events).expect("Space shows the candidate window");
    assert_eq!(table.candidates.len(), table.labels.len());
    assert!(!table.candidates.is_empty());
    assert_eq!(table.candidates[0].text, live_text);
    assert_eq!(table.labels[0].text, "1");

    // Enter commits the selected candidate.
    assert!(handler.process_keyval(RETURN, 0));
    let events = handler.sink_mut().take();
    let commit = commit_text(&events).expect("Enter commits");
    assert_eq!(commit, live_text);
    assert_eq!(commit, "今日");
    // Preedit and lookup table disappear with the commit.
    assert!(events.contains(&EngineEvent::HidePreeditText));
    assert!(events.contains(&EngineEvent::HideLookupTable));

    handler.destroy();
}

#[test]
fn a_missing_daemon_passes_every_key_through() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("absent.sock");
    let config = ClientConfig {
        auto_spawn: false,
        ..ClientConfig::with_endpoint(missing.to_string_lossy())
    };
    let backend = DaemonBackend::new(config);
    let mut handler = EngineHandler::new(backend, RecordingSink::new());

    for keyval in *b"kyou" {
        assert!(!handler.process_keyval(u32::from(keyval), 0));
    }
    assert!(handler.live_request().is_none());
    assert!(handler.sink().events().is_empty());
}

fn preedit_text(events: &[EngineEvent]) -> Option<String> {
    // The latest preedit wins: every key of "kyou" updates it.
    events.iter().rev().find_map(|event| match event {
        EngineEvent::UpdatePreeditText { text, .. } => Some(text.text.clone()),
        _ => None,
    })
}

fn lookup_table(events: &[EngineEvent]) -> Option<&nayuta_ibus::IBusLookupTable> {
    events.iter().find_map(|event| match event {
        EngineEvent::UpdateLookupTable { table, .. } => Some(table),
        _ => None,
    })
}

fn commit_text(events: &[EngineEvent]) -> Option<String> {
    events.iter().find_map(|event| match event {
        EngineEvent::CommitText(text) => Some(text.text.clone()),
        _ => None,
    })
}
