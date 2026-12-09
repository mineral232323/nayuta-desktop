//! # nayuta-daemon
//!
//! Resident conversion daemon: binds the local socket immediately, loads
//! [`NayutaEngine`](nayuta_engine::NayutaEngine) in the background, then serves every
//! `nayuta-proto` request from a thread per connection.
//!
//! The library half ([`DaemonServer`], [`DaemonConfig`]) is what the `nayuta-daemon` binary runs
//! and what integration tests drive in-process on a temporary socket.

#![deny(missing_debug_implementations)]

use std::collections::HashMap;
use std::io;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use interprocess::local_socket::{
    prelude::*, ConnectOptions, Listener as LocalSocketListener, ListenerNonblockingMode,
    ListenerOptions, Stream as LocalSocketStream,
};
use nayuta_engine::{Converter, EngineConfig, NayutaEngine};
#[cfg(unix)]
use nayuta_proto::endpoint_parent_dir;
use nayuta_proto::{
    default_config_path, default_endpoint, read_frame, to_name, write_frame, EngineStatus,
    NayutaConfig, Request, Response, SessionId, PROTOCOL_VERSION,
};
use nayuta_session::{
    auto_english_from_env, live_delay_from_env, AutoEnglishMode, NullConverter, Session,
};

pub mod config_store;
mod signals;
pub mod windows_acl;

pub use config_store::{load_config_file, save_config_file};
pub use signals::{install_signal_handlers, reset_signal_flag, stop_requested};

/// Live-conversion delay used when neither the CLI nor `NAYUTA_LIVE_CONVERSION_MS` sets one.
pub const DEFAULT_LIVE_MS: u32 = 500;

/// How long the single-instance probe waits for an answer.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Idle poll interval of the non-blocking accept loop.
const ACCEPT_POLL: Duration = Duration::from_millis(20);

/// Daemon configuration (CLI flags map 1:1).
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Socket path (Unix) or pipe name (Windows).
    pub socket: String,
    /// Assets directory (`dict/`, `model/`); `None` auto-discovers.
    pub assets: Option<PathBuf>,
    /// Data directory (`user_dict.tsv`, `online_learner.json`); `None` auto-discovers.
    pub data: Option<PathBuf>,
    /// Live-conversion delay advertised to frontends (`0` disables the timer).
    pub live_ms: u32,
    /// ONNX Runtime intra-op thread count per session.
    pub intra_threads: Option<usize>,
    /// Lowercase auto-English behavior (`auto` | `candidates` | `off`).
    pub auto_english: AutoEnglishMode,
    /// Path to `config.toml` used when persisting `SetConfig`.
    pub config_path: PathBuf,
    /// Full user config (when `None`, synthesized from `live_ms` / `auto_english` / `intra_threads`).
    pub user_config: Option<NayutaConfig>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        DaemonConfig {
            socket: default_endpoint(),
            assets: None,
            data: None,
            live_ms: live_delay_from_env(),
            intra_threads: None,
            auto_english: auto_english_from_env(),
            config_path: default_config_path(),
            user_config: None,
        }
    }
}

impl DaemonConfig {
    /// Config for an explicit socket, everything else default.
    pub fn with_socket(socket: impl Into<String>) -> Self {
        DaemonConfig {
            socket: socket.into(),
            ..DaemonConfig::default()
        }
    }

    fn resolved_user_config(&self) -> NayutaConfig {
        if let Some(cfg) = &self.user_config {
            return cfg.clone().sanitized();
        }
        let mut cfg = NayutaConfig {
            live_conversion: self.live_ms > 0,
            live_conversion_ms: if self.live_ms > 0 {
                self.live_ms
            } else {
                DEFAULT_LIVE_MS
            },
            auto_english: self.auto_english.into(),
            ..NayutaConfig::default()
        };
        if let Some(threads) = self.intra_threads {
            cfg.intra_threads = threads;
        }
        cfg.sanitized()
    }
}

/// Daemon failures.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("framing error: {0}")]
    Frame(#[from] nayuta_proto::FrameError),
    #[error("cannot use socket {endpoint}: {source}")]
    Socket {
        endpoint: String,
        #[source]
        source: io::Error,
    },
    #[error("another nayuta-daemon is already serving {0}")]
    AlreadyRunning(String),
}

fn status_code(status: EngineStatus) -> u8 {
    match status {
        EngineStatus::Loading => 0,
        EngineStatus::Ready => 1,
        EngineStatus::Degraded => 2,
        EngineStatus::Failed => 3,
    }
}

fn status_from_code(code: u8) -> EngineStatus {
    match code {
        1 => EngineStatus::Ready,
        2 => EngineStatus::Degraded,
        3 => EngineStatus::Failed,
        _ => EngineStatus::Loading,
    }
}

/// State shared by the accept loop and every connection thread.
#[derive(Debug)]
struct Shared {
    engine: RwLock<Option<Arc<NayutaEngine>>>,
    status: AtomicU8,
    sessions: Mutex<HashMap<SessionId, Arc<Mutex<Session>>>>,
    next_session: AtomicU64,
    shutdown: AtomicBool,
    user_config: RwLock<NayutaConfig>,
    config_path: PathBuf,
}

impl Shared {
    fn new(user_config: NayutaConfig, config_path: PathBuf) -> Self {
        Shared {
            engine: RwLock::new(None),
            status: AtomicU8::new(status_code(EngineStatus::Loading)),
            sessions: Mutex::new(HashMap::new()),
            next_session: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
            user_config: RwLock::new(user_config),
            config_path,
        }
    }

    fn current_config(&self) -> NayutaConfig {
        self.user_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn apply_config(&self, config: NayutaConfig) -> io::Result<NayutaConfig> {
        let sanitized = config.sanitized();
        save_config_file(&self.config_path, &sanitized)?;
        *self
            .user_config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sanitized.clone();
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for session in sessions.values() {
            session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .apply_config(&sanitized);
        }
        if let Some(engine) = self.engine() {
            engine.set_english_enabled(sanitized.english_conversion);
            engine.set_surface_refiner_enabled(sanitized.surface_refiner);
            engine.set_online_learning_enabled(sanitized.online_learning);
        }
        Ok(sanitized)
    }

    fn engine_status(&self) -> EngineStatus {
        status_from_code(self.status.load(Ordering::SeqCst))
    }

    fn set_engine_status(&self, status: EngineStatus) {
        self.status.store(status_code(status), Ordering::SeqCst);
    }

    fn engine(&self) -> Option<Arc<NayutaEngine>> {
        self.engine
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_engine(&self, engine: Option<Arc<NayutaEngine>>) {
        *self
            .engine
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = engine;
    }

    fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    fn session(&self, session_id: SessionId) -> Option<Arc<Mutex<Session>>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .cloned()
    }

    fn status_response(&self) -> Response {
        let engine = self.engine();
        Response::Status {
            engine_status: self.engine_status(),
            has_scorer: engine.as_ref().is_some_and(|engine| engine.has_scorer()),
            has_refiner: engine.as_ref().is_some_and(|engine| engine.has_refiner()),
            online_updates: engine
                .as_ref()
                .map(|engine| engine.online_update_count())
                .unwrap_or(0),
            user_dict_entries: engine
                .as_ref()
                .map(|engine| engine.user_dict_len())
                .unwrap_or(0),
        }
    }

    /// Handles one request; the boolean is `true` when the daemon must stop after replying.
    fn handle(&self, request: &Request) -> (Response, bool) {
        static NULL_CONVERTER: NullConverter = NullConverter;
        let engine = self.engine();
        let converter: &dyn Converter = match engine.as_deref() {
            Some(engine) => engine,
            None => &NULL_CONVERTER,
        };

        match request {
            Request::Hello {
                protocol_version,
                client_name,
            } => {
                if *protocol_version != PROTOCOL_VERSION {
                    return (
                        Response::Error {
                            message: format!(
                                "protocol version mismatch: daemon {PROTOCOL_VERSION}, client {protocol_version}"
                            ),
                        },
                        false,
                    );
                }
                tracing::debug!(client = %client_name, "client connected");
                (
                    Response::Hello {
                        protocol_version: PROTOCOL_VERSION,
                        engine_status: self.engine_status(),
                        daemon_pid: std::process::id(),
                    },
                    false,
                )
            }
            Request::Status => (self.status_response(), false),
            Request::CreateSession => {
                let session_id = self.next_session.fetch_add(1, Ordering::SeqCst);
                let cfg = self.current_config();
                let session = Session::from_config(&cfg);
                self.sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(session_id, Arc::new(Mutex::new(session)));
                (Response::SessionCreated { session_id }, false)
            }
            Request::DestroySession { session_id } => {
                self.sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(session_id);
                (Response::Ok, false)
            }
            Request::ProcessKey {
                session_id,
                key,
                surrounding_context,
                surrounding_context_after,
            } => {
                let Some(session) = self.session(*session_id) else {
                    return (unknown_session(*session_id), false);
                };
                let status = self.engine_status();
                let mut session = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let update = session.process_key(
                    key,
                    surrounding_context.as_deref(),
                    surrounding_context_after.as_deref(),
                    converter,
                    status,
                );
                (Response::Ui(update), false)
            }
            Request::TriggerLiveConvert {
                session_id,
                surrounding_context,
                surrounding_context_after,
            } => {
                let Some(session) = self.session(*session_id) else {
                    return (unknown_session(*session_id), false);
                };
                let status = self.engine_status();
                let mut session = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let update = session.trigger_live_convert(
                    surrounding_context.as_deref(),
                    surrounding_context_after.as_deref(),
                    converter,
                    status,
                );
                (Response::Ui(update), false)
            }
            Request::SelectCandidate {
                session_id,
                index,
                surrounding_context,
                surrounding_context_after,
            } => {
                let Some(session) = self.session(*session_id) else {
                    return (unknown_session(*session_id), false);
                };
                let mut session = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let update = session.select_candidate(
                    *index,
                    surrounding_context.as_deref(),
                    surrounding_context_after.as_deref(),
                    converter,
                );
                (Response::Ui(update), false)
            }
            Request::FocusOut { session_id } => {
                let Some(session) = self.session(*session_id) else {
                    return (unknown_session(*session_id), false);
                };
                let update = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .focus_out();
                (Response::Ui(update), false)
            }
            Request::Reset { session_id } => {
                let Some(session) = self.session(*session_id) else {
                    return (unknown_session(*session_id), false);
                };
                let update = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reset();
                (Response::Ui(update), false)
            }
            Request::SetInputMode { session_id, mode } => {
                let Some(session) = self.session(*session_id) else {
                    return (unknown_session(*session_id), false);
                };
                // Commits a pending composition, like a mode key in MS-IME.
                let update = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_input_mode(*mode);
                (Response::Ui(update), false)
            }
            Request::UserDictAdd { reading, surface } => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.add_user_entry(reading, surface) {
                    Ok(_changed) => (Response::Ok, false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::UserDictRemove { reading, surface } => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.remove_user_entry(reading, surface) {
                    Ok(_changed) => (Response::Ok, false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::UserDictList => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                (Response::UserDictEntries(engine.user_dict_all_entries()), false)
            }
            Request::UserDictExport => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                (Response::UserDictTsv(engine.export_user_dict_tsv()), false)
            }
            Request::UserDictImport { tsv } => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.import_user_dict_tsv(tsv) {
                    Ok(count) => (Response::ImportedCount(count), false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::UserDictClear => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.clear_user_dict() {
                    Ok(()) => (Response::Ok, false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::Shutdown => {
                self.shutdown();
                (Response::Ok, true)
            }
            Request::GetConfig => (Response::Config(self.current_config()), false),
            Request::SetConfig(new_config) => match self.apply_config(new_config.clone()) {
                Ok(saved) => (Response::Config(saved), false),
                Err(error) => (
                    Response::Error {
                        message: format!("failed to save config: {error}"),
                    },
                    false,
                ),
            },
            Request::ResetLearning => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.reset_online_learning() {
                    Ok(()) => (Response::Ok, false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::LearningExport => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.export_online_learning_json() {
                    Ok(json) => (Response::LearningJson(json), false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::LearningImport { json } => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.import_online_learning_json(json) {
                    Ok(updates) => (Response::LearningUpdates(updates), false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::EnglishWordsGet => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.read_user_english_words() {
                    Ok(content) => (Response::EnglishWords(content), false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
            Request::EnglishWordsSet { content } => {
                let Some(engine) = engine.as_deref() else {
                    return (engine_unavailable(), false);
                };
                match engine.write_user_english_words(content) {
                    Ok(()) => (Response::Ok, false),
                    Err(error) => (
                        Response::Error {
                            message: error.to_string(),
                        },
                        false,
                    ),
                }
            }
        }
    }
}

fn unknown_session(session_id: SessionId) -> Response {
    Response::Error {
        message: format!("unknown session {session_id}"),
    }
}

fn engine_unavailable() -> Response {
    Response::Error {
        message: "engine is not ready yet".to_string(),
    }
}

/// A bound, serving daemon.
pub struct DaemonServer {
    shared: Arc<Shared>,
    listener: Option<LocalSocketListener>,
    loader: Option<JoinHandle<()>>,
    config: DaemonConfig,
}

impl Drop for DaemonServer {
    fn drop(&mut self) {
        self.listener.take();
        if let Some(loader) = self.loader.take() {
            let _ = loader.join();
        }
    }
}

impl std::fmt::Debug for DaemonServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonServer")
            .field("socket", &self.config.socket)
            .field("engine_status", &self.shared.engine_status())
            .finish()
    }
}

impl DaemonServer {
    /// Binds the socket and starts loading the engine in the background.
    ///
    /// Returns [`DaemonError::AlreadyRunning`] when a live daemon already answers on the
    /// endpoint; a stale socket file is removed and rebound.
    pub fn bind(config: DaemonConfig) -> Result<Self, DaemonError> {
        if probe_endpoint(&config.socket) {
            return Err(DaemonError::AlreadyRunning(config.socket));
        }
        prepare_socket_path(&config.socket)?;

        let name = to_name(&config.socket).map_err(|source| DaemonError::Socket {
            endpoint: config.socket.clone(),
            source,
        })?;
        // The binding is reassigned only by the Windows AppContainer ACL below.
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut listener_opts = ListenerOptions::new()
            .name(name)
            .nonblocking(ListenerNonblockingMode::Accept)
            .reclaim_name(true);
        #[cfg(windows)]
        {
            use interprocess::os::windows::local_socket::ListenerOptionsExt;
            match windows_acl::appcontainer_security_descriptor() {
                Ok(sd) => {
                    listener_opts = listener_opts.security_descriptor(sd);
                }
                Err(error) => {
                    tracing::warn!(error = %error, "could not construct AppContainer ACL; using default pipe ACL");
                }
            }
        }
        let listener = listener_opts
            .create_sync()
            .map_err(|source| DaemonError::Socket {
                endpoint: config.socket.clone(),
                source,
            })?;
        tighten_socket_permissions(&config.socket);

        let user_config = config.resolved_user_config();
        let shared = Arc::new(Shared::new(user_config.clone(), config.config_path.clone()));
        let loader = start_engine_load(&shared, &config, user_config.intra_threads);
        tracing::info!(socket = %config.socket, "nayuta-daemon listening");
        Ok(DaemonServer {
            shared,
            listener: Some(listener),
            loader,
            config,
        })
    }

    /// Endpoint this server is bound to.
    pub fn endpoint(&self) -> &str {
        &self.config.socket
    }

    /// Current engine status.
    pub fn engine_status(&self) -> EngineStatus {
        self.shared.engine_status()
    }

    /// Blocks, serving clients until `Shutdown` or a signal.
    pub fn serve(mut self) -> Result<(), DaemonError> {
        let shared = Arc::clone(&self.shared);
        let listener = self.listener.take();
        let socket = self.config.socket.clone();
        if let Some(listener) = listener {
            let incoming = listener.incoming();
            for connection in incoming {
                if shared.is_shutdown() || stop_requested() {
                    break;
                }
                match connection {
                    Ok(stream) => {
                        let shared = Arc::clone(&shared);
                        std::thread::spawn(move || serve_connection(shared, stream));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(ACCEPT_POLL);
                    }
                    Err(error) => {
                        tracing::warn!("accept failed: {error}");
                        std::thread::sleep(ACCEPT_POLL);
                    }
                }
            }
            drop(listener);
        }
        remove_socket_file(&socket);
        if let Some(loader) = self.loader.take() {
            let _ = loader.join();
        }
        tracing::info!("nayuta-daemon stopped");
        Ok(())
    }

    /// Serves on a background thread and returns a handle for shutdown/join.
    pub fn spawn(self) -> DaemonHandle {
        let shared = Arc::clone(&self.shared);
        let endpoint = self.config.socket.clone();
        let handle = std::thread::Builder::new()
            .name("nayuta-daemon".to_string())
            .spawn(move || {
                if let Err(error) = self.serve() {
                    tracing::error!("daemon stopped with an error: {error}");
                }
            })
            .expect("failed to spawn the daemon thread");
        DaemonHandle {
            shared,
            endpoint,
            thread: Some(handle),
        }
    }
}

/// Handle to a daemon serving on a background thread.
#[derive(Debug)]
pub struct DaemonHandle {
    shared: Arc<Shared>,
    endpoint: String,
    thread: Option<JoinHandle<()>>,
}

impl DaemonHandle {
    /// Endpoint the daemon is bound to.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Current engine status.
    pub fn engine_status(&self) -> EngineStatus {
        self.shared.engine_status()
    }

    /// Asks the daemon to stop after the current request.
    pub fn shutdown(&self) {
        self.shared.shutdown();
    }

    /// Waits for the accept loop to finish.
    pub fn join(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn start_engine_load(
    shared: &Arc<Shared>,
    config: &DaemonConfig,
    intra_threads: usize,
) -> Option<JoinHandle<()>> {
    let loader = Arc::clone(shared);
    let config = config.clone();
    let spawned = std::thread::Builder::new()
        .name("nayuta-engine-load".to_string())
        .spawn(move || {
            let cfg = loader.current_config();
            let engine_config = EngineConfig {
                assets_dir: config.assets.clone(),
                data_dir: config.data.clone(),
                intra_threads: Some(config.intra_threads.unwrap_or(intra_threads)),
                // The learner only loads when the user enabled it, so read the setting before
                // opening the engine.
                online_learning_enabled: Some(cfg.online_learning),
                ..EngineConfig::default()
            };
            match NayutaEngine::open(engine_config) {
                Ok(engine) => {
                    engine.set_english_enabled(cfg.english_conversion);
                    engine.set_surface_refiner_enabled(cfg.surface_refiner);
                    engine.set_online_learning_enabled(cfg.online_learning);
                    let status = if engine.has_scorer() {
                        EngineStatus::Ready
                    } else {
                        EngineStatus::Degraded
                    };
                    loader.set_engine(Some(Arc::new(engine)));
                    loader.set_engine_status(status);
                    tracing::info!("engine ready ({status:?})");
                }
                Err(error) => {
                    loader.set_engine(None);
                    loader.set_engine_status(EngineStatus::Failed);
                    tracing::error!("engine failed to load: {error}");
                }
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(error) => {
            tracing::error!("could not start the engine loader: {error}");
            shared.set_engine_status(EngineStatus::Failed);
            None
        }
    }
}

fn serve_connection(shared: Arc<Shared>, mut stream: LocalSocketStream) {
    loop {
        let request = match read_frame::<_, Request>(&mut stream) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(error) => {
                tracing::debug!("client hung up: {error}");
                break;
            }
        };
        let (response, stop) = shared.handle(&request);
        if let Err(error) = write_frame(&mut stream, &response) {
            tracing::debug!("failed to reply: {error}");
            break;
        }
        if stop {
            break;
        }
    }
}

/// Probes `endpoint`, returning `true` when a live daemon answers `Hello`.
fn probe_endpoint(endpoint: &str) -> bool {
    let endpoint = endpoint.to_string();
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("nayuta-daemon-probe".to_string())
        .spawn(move || {
            let _ = sender.send(probe_once(&endpoint));
        });
    if spawned.is_err() {
        return false;
    }
    receiver.recv_timeout(PROBE_TIMEOUT).unwrap_or(false)
}

fn probe_once(endpoint: &str) -> bool {
    let Ok(name) = to_name(endpoint) else {
        return false;
    };
    let Ok(mut stream) = ConnectOptions::new()
        .name(name)
        .wait_mode(interprocess::ConnectWaitMode::Timeout(Duration::from_millis(200)))
        .connect_sync()
    else {
        return false;
    };
    let hello = Request::Hello {
        protocol_version: PROTOCOL_VERSION,
        client_name: "nayuta-daemon-probe".to_string(),
    };
    if write_frame(&mut stream, &hello).is_err() {
        return false;
    }
    matches!(
        read_frame::<_, Response>(&mut stream),
        Ok(Some(Response::Hello { .. }))
    )
}

/// Creates the parent directory (mode `0700`) and removes a stale socket file.
fn prepare_socket_path(endpoint: &str) -> Result<(), DaemonError> {
    #[cfg(unix)]
    {
        if let Some(parent) = endpoint_parent_dir(endpoint) {
            if !parent.as_os_str().is_empty() {
                create_private_dir(&parent)?;
            }
        }
        let path = Path::new(endpoint);
        if path.exists() {
            tracing::warn!(socket = %endpoint, "removing stale socket file");
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(DaemonError::Socket {
                        endpoint: endpoint.to_string(),
                        source,
                    })
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = endpoint;
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt;

    // A socket directly inside a pre-existing directory (`--socket /tmp/nayuta-test.sock`) must
    // not touch that directory's mode: it is not ours to tighten, and `chmod` on a shared parent
    // such as /tmp fails with EPERM.
    if dir.exists() {
        return Ok(());
    }

    if let Err(source) = std::fs::create_dir_all(dir) {
        // Lost a race with another process creating it: it exists, so carry on.
        if !dir.exists() {
            return Err(DaemonError::Socket {
                endpoint: dir.display().to_string(),
                source,
            });
        }
        return Ok(());
    }

    match std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
        Ok(()) => Ok(()),
        // Not ours to chmod after all (another user created it in the meantime); the bind itself
        // reports the real problem if the directory is unusable.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            tracing::warn!(dir = %dir.display(), "could not tighten socket directory permissions: {error}");
            Ok(())
        }
        Err(source) => Err(DaemonError::Socket {
            endpoint: dir.display().to_string(),
            source,
        }),
    }
}

#[cfg(unix)]
fn tighten_socket_permissions(endpoint: &str) {
    use std::os::unix::fs::PermissionsExt;

    let _ = std::fs::set_permissions(endpoint, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn tighten_socket_permissions(_endpoint: &str) {}

#[cfg(unix)]
fn remove_socket_file(endpoint: &str) {
    let _ = std::fs::remove_file(endpoint);
}

#[cfg(not(unix))]
fn remove_socket_file(_endpoint: &str) {}
