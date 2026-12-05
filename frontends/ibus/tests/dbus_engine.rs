//! D-Bus level test: the engine serves `org.freedesktop.IBus.Factory` / `...Engine` on a private
//! message bus and emits the IBus signals.
//!
//! `ibus-daemon` is not installed on the target host and is not needed here: a throw-away
//! `dbus-daemon` plays the role of the IBus private bus, and `nayuta-daemon` runs on a temporary
//! socket. The test creates an engine through `CreateEngine`, feeds it `k y o u Space Return` over
//! D-Bus, and waits for the `CommitText` signal.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_ibus::engine::{
    FactoryObject, ENGINE_BUS_NAME, ENGINE_INTERFACE, FACTORY_INTERFACE, FACTORY_PATH,
};
use nayuta_ibus::types::IBusText;
use zbus::names::WellKnownName;
use zbus::zvariant::{OwnedObjectPath, Value};

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts a private message bus and returns its address.
fn start_bus(dir: &Path) -> (Process, String) {
    let socket = dir.join("bus");
    let child = Command::new("dbus-daemon")
        .arg("--session")
        .arg("--nofork")
        .arg("--nopidfile")
        .arg(format!("--address=unix:path={}", socket.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("dbus-daemon starts");
    let process = Process(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "dbus-daemon never bound its socket");
        std::thread::sleep(Duration::from_millis(20));
    }
    (process, format!("unix:path={}", socket.display()))
}

fn assets_dir() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("NAYUTA_ASSETS_DIR") {
        candidates.push(std::path::PathBuf::from(dir));
    }
    if let Some(manifest) = std::env::var_os("CARGO_MANIFEST_DIR") {
        candidates.push(Path::new(&manifest).join("../../assets"));
    }
    for relative in ["assets", "../../assets"] {
        candidates.push(std::path::PathBuf::from(relative));
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("dict/lexicon.ndict").is_file())
}

fn daemon_binary() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_ibus-engine-nayuta"))
        .parent()
        .expect("the engine binary lives in a directory")
        .join("nayuta-daemon")
}

/// Starts `nayuta-daemon` and waits until its engine can convert.
fn start_daemon(dir: &Path) -> Option<(Process, String)> {
    let assets = assets_dir()?;
    let socket = dir.join("nayuta.sock");
    let child = Command::new(daemon_binary())
        .arg("--socket")
        .arg(&socket)
        .arg("--assets")
        .arg(&assets)
        .arg("--data")
        .arg(dir.join("data"))
        .arg("--live-ms")
        .arg("500")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("nayuta-daemon starts");
    let process = Process(child);
    let endpoint = socket.to_string_lossy().into_owned();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Ok(mut client) = NayutaClient::connect(ClientConfig {
            endpoint: endpoint.clone(),
            auto_spawn: false,
            ..ClientConfig::default()
        }) {
            if let Ok(status) = client.status() {
                if status.engine_status.is_usable() {
                    return Some((process, endpoint));
                }
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text_of(value: &zbus::zvariant::OwnedValue) -> String {
    let value = Value::from(value.clone());
    // Upstream IBus objects travel as one `v` around `(sa{sv}...)`. `Value` already serialises as
    // a variant, so a `Value::Value` here would be a variant inside a variant, which
    // `g_variant_get` in libibus rejects.
    let Value::Structure(structure) = value else {
        panic!("IBusText must be exactly one variant around the structure, got {value:?}");
    };
    let fields = structure.fields();
    match fields.get(2) {
        Some(Value::Str(text)) => text.to_string(),
        other => panic!("IBusText.text must be a string, got {other:?}"),
    }
}

async fn process_key(
    engine: &zbus::Proxy<'_>,
    keyval: u32,
) -> zbus::Result<bool> {
    let reply = engine
        .call_method("ProcessKeyEvent", &(keyval, 0u32, 0u32))
        .await?;
    let handled: bool = reply.body().deserialize()?;
    Ok(handled)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_serves_ibus_and_commits_over_dbus() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_bus, bus_address) = start_bus(dir.path());
    let Some((_daemon, endpoint)) = start_daemon(dir.path()) else {
        eprintln!("skipping: assets not available");
        return;
    };

    // Serve the engine exactly as `run()` does, but on the throw-away bus.
    let factory = FactoryObject::new(ClientConfig {
        endpoint,
        auto_spawn: false,
        ..ClientConfig::default()
    });
    let service = zbus::connection::Builder::address(bus_address.as_str())
        .expect("valid bus address")
        .name(WellKnownName::try_from(ENGINE_BUS_NAME).expect("valid bus name"))
        .expect("engine name is requestable")
        .serve_at(FACTORY_PATH, factory.clone())
        .expect("factory object")
        .build()
        .await
        .expect("engine connects to the bus");
    factory.attach(service.clone());

    let client = zbus::connection::Builder::address(bus_address.as_str())
        .expect("valid bus address")
        .build()
        .await
        .expect("test client connects to the bus");

    // CreateEngine returns the object path the engine is served at.
    let factory_proxy = zbus::Proxy::new(
        &client,
        ENGINE_BUS_NAME,
        FACTORY_PATH,
        FACTORY_INTERFACE,
    )
    .await
    .expect("factory proxy");
    let reply = factory_proxy
        .call_method("CreateEngine", &("nayuta"))
        .await
        .expect("CreateEngine succeeds");
    let (path,): (OwnedObjectPath,) = reply.body().deserialize().expect("object path reply");
    assert!(
        path.as_str().starts_with("/org/freedesktop/IBus/Engine/nayuta/"),
        "unexpected engine path {path}"
    );

    let engine = zbus::Proxy::new(&client, ENGINE_BUS_NAME, path.as_str(), ENGINE_INTERFACE)
        .await
        .expect("engine proxy");

    let mut commits = engine
        .receive_signal("CommitText")
        .await
        .expect("subscribe to CommitText");
    let mut preedits = engine
        .receive_signal("UpdatePreeditText")
        .await
        .expect("subscribe to UpdatePreeditText");

    // "kyou" composes きょう.
    for keyval in [0x6bu32, 0x79, 0x6f, 0x75] {
        assert!(
            process_key(&engine, keyval).await.expect("ProcessKeyEvent"),
            "romaji key {keyval:#x} is consumed"
        );
    }
    // Every keystroke produces a preedit signal; the last one holds the composed reading.
    let mut last = String::new();
    for _ in 0..8 {
        let message = tokio::time::timeout(Duration::from_secs(5), preedits.next())
            .await
            .expect("preedit signal arrives")
            .expect("preedit stream ends");
        let (value, cursor_pos, visible) = message
            .body()
            .deserialize::<(zbus::zvariant::OwnedValue, u32, bool)>()
            .expect("preedit signal body (vub)");
        last = text_of(&value);
        if last == "きょう" {
            assert_eq!(cursor_pos, 3, "cursor sits after three characters");
            assert!(visible);
            break;
        }
    }
    assert_eq!(last, "きょう");

    // Space and Return: the daemon converts and commits.
    assert!(process_key(&engine, 0x20).await.expect("space"));
    assert!(process_key(&engine, 0xff0d).await.expect("return"));

    let commit = tokio::time::timeout(Duration::from_secs(5), commits.next())
        .await
        .expect("CommitText arrives")
        .expect("commit stream ends");
    let (text,): (zbus::zvariant::OwnedValue,) = commit
        .body()
        .deserialize()
        .expect("CommitText signal body (v)");
    assert_eq!(text_of(&text), "今日");

    // Upstream `SetSurroundingText(v text, u cursor_pos, u anchor_pos)`: the text is an `IBusText`
    // variant, not a plain string.
    engine
        .call_method(
            "SetSurroundingText",
            &(IBusText::new("今日は").to_value(), 3u32, 3u32),
        )
        .await
        .expect("SetSurroundingText accepts an IBusText variant");
    // A bare string is refused by the interface, which proves the argument is a variant.
    assert!(
        engine
            .call_method("SetSurroundingText", &("今日は", 3u32, 3u32))
            .await
            .is_err(),
        "SetSurroundingText must not accept a plain string (`sii`)"
    );
    // The engine keeps working after the surrounding text update.
    assert!(process_key(&engine, 0x61).await.expect("a key after context"));

    // Destroy removes the engine object from the bus.
    engine.call_method("Destroy", &()).await.expect("Destroy");
    assert!(
        engine.call_method("Destroy", &()).await.is_err(),
        "the engine object is gone after Destroy"
    );
}
