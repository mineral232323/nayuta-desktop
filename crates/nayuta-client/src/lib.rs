//! # nayuta-client
//!
//! Synchronous client for `nayuta-daemon`: framing, auto-start, safe reconnect and typed
//! helpers for every request/response pair of `docs/PROTOCOL.md`.
//!
//! ```no_run
//! use nayuta_client::{ClientConfig, NayutaClient};
//! use nayuta_proto::{KeyCode, KeyEvent};
//!
//! # fn main() -> Result<(), nayuta_client::ClientError> {
//! let mut client = NayutaClient::connect_or_spawn(ClientConfig::default())?;
//! let session = client.create_session()?;
//! let update = client.process_key(session, &KeyEvent::ch('a'), None, None)?;
//! println!("{:?}", update.preedit);
//! client.destroy_session(session)?;
//! # Ok(())
//! # }
//! ```

#![deny(missing_debug_implementations)]

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use interprocess::local_socket::{ConnectOptions, Stream};
use nayuta_proto::{
    default_endpoint, read_frame, to_name, write_frame, EngineStatus, FrameError, InputMode,
    KeyEvent, NayutaConfig, Request, Response, SessionId, UiUpdate, PROTOCOL_VERSION,
};

/// Environment variable pointing at the daemon binary used by `auto_spawn`.
pub const DAEMON_BIN_ENV: &str = "NAYUTA_DAEMON_BIN";

/// File name of the daemon binary.
pub const DAEMON_BIN_NAME: &str = "nayuta-daemon";

/// Default client name reported in `Request::Hello`.
pub const DEFAULT_CLIENT_NAME: &str = "nayuta-client";

/// Delay between connection attempts while auto-spawning the daemon.
const SPAWN_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Number of connection attempts after spawning the daemon (20ms × 25 = 500ms).
const SPAWN_RETRIES: usize = 25;

/// Everything needed to connect.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Socket path (Unix) or pipe name (Windows); defaults to [`default_endpoint`].
    pub endpoint: String,
    /// Name reported to the daemon in `Hello`.
    pub client_name: String,
    /// Spawn `nayuta-daemon` when the first connect fails.
    pub auto_spawn: bool,
    /// Explicit daemon binary; `None` uses `NAYUTA_DAEMON_BIN`, then the sibling binary, then
    /// `PATH`.
    pub daemon_bin: Option<PathBuf>,
    /// Connect timeout, and the time budget spent retrying after an auto-spawn.
    pub timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            endpoint: default_endpoint(),
            client_name: DEFAULT_CLIENT_NAME.to_string(),
            auto_spawn: true,
            daemon_bin: None,
            timeout: Duration::from_secs(2),
        }
    }
}

impl ClientConfig {
    /// Config for an explicit endpoint, with auto-spawn enabled.
    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        ClientConfig {
            endpoint: endpoint.into(),
            ..ClientConfig::default()
        }
    }
}

/// Errors produced by the client.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("local socket error: {0}")]
    Io(#[from] io::Error),
    #[error("framing error: {0}")]
    Frame(#[from] FrameError),
    #[error("could not connect to {endpoint}: {source}")]
    Connect {
        endpoint: String,
        #[source]
        source: io::Error,
    },
    #[error("daemon reported an error: {0}")]
    Remote(String),
    #[error("unexpected response (expected {expected})")]
    Unexpected { expected: &'static str },
    #[error("protocol version mismatch: daemon speaks {daemon}, client speaks {client}")]
    VersionMismatch { daemon: u32, client: u32 },
    #[error("failed to start {bin}: {source}")]
    Spawn {
        bin: String,
        #[source]
        source: io::Error,
    },
}

/// What the daemon answered to `Hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloInfo {
    pub protocol_version: u32,
    pub engine_status: EngineStatus,
    pub daemon_pid: u32,
}

/// What the daemon answered to `Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusInfo {
    pub engine_status: EngineStatus,
    pub has_scorer: bool,
    pub has_refiner: bool,
    pub online_updates: u64,
    pub user_dict_entries: usize,
}

/// A connected daemon session stream.
pub struct NayutaClient {
    stream: Stream,
    config: ClientConfig,
    hello: HelloInfo,
}

impl fmt::Debug for NayutaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NayutaClient")
            .field("endpoint", &self.config.endpoint)
            .field("client_name", &self.config.client_name)
            .field("hello", &self.hello)
            .finish()
    }
}

impl NayutaClient {
    /// Connects (without spawning) and performs the `Hello` handshake.
    pub fn connect(config: ClientConfig) -> Result<Self, ClientError> {
        let (stream, hello) = Self::open(&config)?;
        Ok(NayutaClient {
            stream,
            config,
            hello,
        })
    }

    /// Connects, spawning `nayuta-daemon` when allowed and the first attempt fails.
    pub fn connect_or_spawn(config: ClientConfig) -> Result<Self, ClientError> {
        match Self::connect(config.clone()) {
            Ok(client) => Ok(client),
            Err(first) => {
                if !config.auto_spawn {
                    return Err(first);
                }
                if let Err(source) = spawn_daemon(&config) {
                    return Err(ClientError::Spawn {
                        bin: resolve_daemon_bin(&config).display().to_string(),
                        source,
                    });
                }
                let deadline = std::time::Instant::now() + config.timeout;
                let mut last = first;
                for _ in 0..SPAWN_RETRIES {
                    std::thread::sleep(SPAWN_RETRY_DELAY);
                    match Self::connect(config.clone()) {
                        Ok(client) => return Ok(client),
                        Err(error) => last = error,
                    }
                    if std::time::Instant::now() > deadline {
                        break;
                    }
                }
                Err(last)
            }
        }
    }

    fn open(config: &ClientConfig) -> Result<(Stream, HelloInfo), ClientError> {
        let name = to_name(&config.endpoint).map_err(|source| ClientError::Connect {
            endpoint: config.endpoint.clone(),
            source,
        })?;
        let stream = ConnectOptions::new()
            .name(name)
            .wait_mode(interprocess::ConnectWaitMode::Timeout(
                config.timeout,
            ))
            .connect_sync()
            .map_err(|source| ClientError::Connect {
                endpoint: config.endpoint.clone(),
                source,
            })?;
        let mut client = NayutaClient {
            stream,
            config: config.clone(),
            hello: HelloInfo {
                protocol_version: PROTOCOL_VERSION,
                engine_status: EngineStatus::Loading,
                daemon_pid: 0,
            },
        };
        client.hello = client.handshake()?;
        Ok((client.stream, client.hello))
    }

    /// Configuration this client was built with.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Result of the initial `Hello`.
    pub fn hello_info(&self) -> HelloInfo {
        self.hello
    }

    /// Endpoint this client is connected to.
    pub fn endpoint(&self) -> &str {
        &self.config.endpoint
    }

    /// Re-opens the stream and repeats the `Hello` handshake.
    pub fn reconnect(&mut self) -> Result<(), ClientError> {
        let (stream, hello) = Self::open(&self.config)?;
        self.stream = stream;
        self.hello = hello;
        Ok(())
    }

    fn handshake(&mut self) -> Result<HelloInfo, ClientError> {
        let request = Request::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: self.config.client_name.clone(),
        };
        let response = self.roundtrip(&request)?;
        match response {
            Response::Hello {
                protocol_version,
                engine_status,
                daemon_pid,
            } => {
                if protocol_version != PROTOCOL_VERSION {
                    return Err(ClientError::VersionMismatch {
                        daemon: protocol_version,
                        client: PROTOCOL_VERSION,
                    });
                }
                Ok(HelloInfo {
                    protocol_version,
                    engine_status,
                    daemon_pid,
                })
            }
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "Hello",
            }),
        }
    }

    fn write_request(&mut self, request: &Request) -> Result<(), ClientError> {
        write_frame(&mut self.stream, request)?;
        Ok(())
    }

    fn read_response(&mut self) -> Result<Response, ClientError> {
        match read_frame::<_, Response>(&mut self.stream)? {
            Some(response) => Ok(response),
            None => Err(ClientError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "daemon closed the connection",
            ))),
        }
    }

    /// One immediate request/response exchange, no reconnect.
    fn roundtrip(&mut self, request: &Request) -> Result<Response, ClientError> {
        self.write_request(request)?;
        self.read_response()
    }

    /// Sends a request, transparently reconnecting and retrying once on a transport failure.
    pub fn send(&mut self, request: &Request) -> Result<Response, ClientError> {
        let retryable = !matches!(request, Request::Shutdown);
        match self.roundtrip(request) {
            Ok(response) => Ok(response),
            Err(error) if retryable && error.is_transport() => {
                self.reconnect()?;
                self.roundtrip(request)
            }
            Err(error) => Err(error),
        }
    }

    /// Raw typed request/response.
    pub fn request(&mut self, request: &Request) -> Result<Response, ClientError> {
        self.send(request)
    }

    fn session_ui(&mut self, request: &Request) -> Result<UiUpdate, ClientError> {
        expect_ui(self.send(request)?)
    }

    /// `Status`.
    pub fn status(&mut self) -> Result<StatusInfo, ClientError> {
        match self.send(&Request::Status)? {
            Response::Status {
                engine_status,
                has_scorer,
                has_refiner,
                online_updates,
                user_dict_entries,
            } => Ok(StatusInfo {
                engine_status,
                has_scorer,
                has_refiner,
                online_updates,
                user_dict_entries,
            }),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected { expected: "Status" }),
        }
    }

    /// `CreateSession`.
    pub fn create_session(&mut self) -> Result<SessionId, ClientError> {
        match self.send(&Request::CreateSession)? {
            Response::SessionCreated { session_id } => Ok(session_id),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "SessionCreated",
            }),
        }
    }

    /// `DestroySession`.
    pub fn destroy_session(&mut self, session_id: SessionId) -> Result<(), ClientError> {
        expect_ok(self.send(&Request::DestroySession { session_id })?)
    }

    /// `ProcessKey`.
    pub fn process_key(
        &mut self,
        session_id: SessionId,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Result<UiUpdate, ClientError> {
        self.session_ui(&Request::ProcessKey {
            session_id,
            key: key.clone(),
            surrounding_context: surrounding_context.map(str::to_string),
            surrounding_context_after: surrounding_context_after.map(str::to_string),
        })
    }

    /// `TriggerLiveConvert`.
    pub fn trigger_live_convert(
        &mut self,
        session_id: SessionId,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Result<UiUpdate, ClientError> {
        self.session_ui(&Request::TriggerLiveConvert {
            session_id,
            surrounding_context: surrounding_context.map(str::to_string),
            surrounding_context_after: surrounding_context_after.map(str::to_string),
        })
    }

    /// `SelectCandidate`.
    pub fn select_candidate(
        &mut self,
        session_id: SessionId,
        index: usize,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Result<UiUpdate, ClientError> {
        self.session_ui(&Request::SelectCandidate {
            session_id,
            index,
            surrounding_context: surrounding_context.map(str::to_string),
            surrounding_context_after: surrounding_context_after.map(str::to_string),
        })
    }

    /// `FocusOut`.
    pub fn focus_out(&mut self, session_id: SessionId) -> Result<UiUpdate, ClientError> {
        self.session_ui(&Request::FocusOut { session_id })
    }

    /// `Reset`.
    pub fn reset(&mut self, session_id: SessionId) -> Result<UiUpdate, ClientError> {
        self.session_ui(&Request::Reset { session_id })
    }

    /// `SetInputMode`: switches the session between Japanese and direct input.
    pub fn set_input_mode(
        &mut self,
        session_id: SessionId,
        mode: InputMode,
    ) -> Result<UiUpdate, ClientError> {
        self.session_ui(&Request::SetInputMode { session_id, mode })
    }

    /// `UserDictAdd`; returns whether the entry was new.
    pub fn user_dict_add(
        &mut self,
        reading: &str,
        surface: &str,
    ) -> Result<Response, ClientError> {
        self.send(&Request::UserDictAdd {
            reading: reading.to_string(),
            surface: surface.to_string(),
        })
    }

    /// `UserDictRemove`.
    pub fn user_dict_remove(
        &mut self,
        reading: &str,
        surface: &str,
    ) -> Result<Response, ClientError> {
        self.send(&Request::UserDictRemove {
            reading: reading.to_string(),
            surface: surface.to_string(),
        })
    }

    /// `UserDictList`.
    pub fn user_dict_list(&mut self) -> Result<Vec<(String, String)>, ClientError> {
        match self.send(&Request::UserDictList)? {
            Response::UserDictEntries(entries) => Ok(entries),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "UserDictEntries",
            }),
        }
    }

    /// `UserDictExport`: exports the user dictionary as `reading\tsurface\n` TSV.
    pub fn user_dict_export(&mut self) -> Result<String, ClientError> {
        match self.send(&Request::UserDictExport)? {
            Response::UserDictTsv(tsv) => Ok(tsv),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "UserDictTsv",
            }),
        }
    }

    /// `UserDictImport`: imports `reading\tsurface\n` TSV lines and returns newly added count.
    pub fn user_dict_import(&mut self, tsv: &str) -> Result<usize, ClientError> {
        match self.send(&Request::UserDictImport {
            tsv: tsv.to_string(),
        })? {
            Response::ImportedCount(count) => Ok(count),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "ImportedCount",
            }),
        }
    }

    /// `UserDictClear`: removes every entry in the user dictionary.
    pub fn user_dict_clear(&mut self) -> Result<(), ClientError> {
        expect_ok(self.send(&Request::UserDictClear)?)
    }

    /// `Shutdown`; the daemon replies before exiting.
    pub fn shutdown(&mut self) -> Result<(), ClientError> {
        expect_ok(self.send(&Request::Shutdown)?)
    }

    /// `GetConfig`.
    pub fn get_config(&mut self) -> Result<NayutaConfig, ClientError> {
        match self.send(&Request::GetConfig)? {
            Response::Config(config) => Ok(config),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected { expected: "Config" }),
        }
    }

    /// `SetConfig`: persists to `config.toml` and applies immediately to active sessions.
    pub fn set_config(&mut self, config: &NayutaConfig) -> Result<NayutaConfig, ClientError> {
        match self.send(&Request::SetConfig(config.clone()))? {
            Response::Config(saved) => Ok(saved),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected { expected: "Config" }),
        }
    }

    /// `ResetLearning`.
    pub fn reset_learning(&mut self) -> Result<(), ClientError> {
        expect_ok(self.send(&Request::ResetLearning)?)
    }

    /// `LearningExport`: exports `online_learner.json`.
    pub fn learning_export(&mut self) -> Result<String, ClientError> {
        match self.send(&Request::LearningExport)? {
            Response::LearningJson(json) => Ok(json),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "LearningJson",
            }),
        }
    }

    /// `LearningImport`: imports `online_learner.json` and returns the new update count.
    pub fn learning_import(&mut self, json: &str) -> Result<u64, ClientError> {
        match self.send(&Request::LearningImport {
            json: json.to_string(),
        })? {
            Response::LearningUpdates(updates) => Ok(updates),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "LearningUpdates",
            }),
        }
    }

    /// `EnglishWordsGet`: reads `<data_dir>/en_words.txt`.
    pub fn english_words_get(&mut self) -> Result<String, ClientError> {
        match self.send(&Request::EnglishWordsGet)? {
            Response::EnglishWords(content) => Ok(content),
            Response::Error { message } => Err(ClientError::Remote(message)),
            _ => Err(ClientError::Unexpected {
                expected: "EnglishWords",
            }),
        }
    }

    /// `EnglishWordsSet`: saves `<data_dir>/en_words.txt` and reloads the daemon's word list.
    pub fn english_words_set(&mut self, content: &str) -> Result<(), ClientError> {
        expect_ok(self.send(&Request::EnglishWordsSet {
            content: content.to_string(),
        })?)
    }
}

impl ClientError {
    fn is_transport(&self) -> bool {
        matches!(self, ClientError::Io(_) | ClientError::Frame(FrameError::Io(_)))
    }
}

fn expect_ok(response: Response) -> Result<(), ClientError> {
    match response {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(ClientError::Remote(message)),
        _ => Err(ClientError::Unexpected { expected: "Ok" }),
    }
}

fn expect_ui(response: Response) -> Result<UiUpdate, ClientError> {
    match response {
        Response::Ui(update) => Ok(update),
        Response::Error { message } => Err(ClientError::Remote(message)),
        _ => Err(ClientError::Unexpected { expected: "Ui" }),
    }
}

/// Resolves the daemon binary to spawn.
///
/// Order: `NAYUTA_DAEMON_BIN`, the explicit `daemon_bin`, a sibling of the current executable,
/// finally `nayuta-daemon` from `PATH`.
pub fn resolve_daemon_bin(config: &ClientConfig) -> PathBuf {
    if let Some(path) = std::env::var_os(DAEMON_BIN_ENV) {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    if let Some(path) = config.daemon_bin.clone() {
        return path;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(format!("{DAEMON_BIN_NAME}{}", std::env::consts::EXE_SUFFIX));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    #[cfg(windows)]
    {
        for env_key in ["ProgramFiles", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(env_key) {
                let candidate = PathBuf::from(base)
                    .join("Nayuta")
                    .join(format!("{DAEMON_BIN_NAME}.exe"));
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from(format!("{DAEMON_BIN_NAME}{}", std::env::consts::EXE_SUFFIX))
}

fn spawn_daemon(config: &ClientConfig) -> io::Result<()> {
    let bin = resolve_daemon_bin(config);
    let mut command = Command::new(&bin);
    command
        .arg("--socket")
        .arg(&config.endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        // Detach from the frontend's process group so terminal signals do not kill the daemon.
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW | DETACHED_PROCESS so auto-spawn never flashes a console window.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    command.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_honours_the_socket_environment() {
        // `default_endpoint` is the only source of the default endpoint.
        let config = ClientConfig::default();
        assert_eq!(config.endpoint, default_endpoint());
        assert_eq!(config.client_name, DEFAULT_CLIENT_NAME);
        assert!(config.auto_spawn);
    }

    #[test]
    fn with_endpoint_overrides_only_the_endpoint() {
        let config = ClientConfig::with_endpoint("/tmp/nayuta-test.sock");
        assert_eq!(config.endpoint, "/tmp/nayuta-test.sock");
        assert_eq!(config.client_name, DEFAULT_CLIENT_NAME);
    }

    #[test]
    fn connect_to_a_missing_socket_reports_the_endpoint() {
        let config = ClientConfig {
            auto_spawn: false,
            ..ClientConfig::with_endpoint("/tmp/nayuta-does-not-exist-12345.sock")
        };
        let error = NayutaClient::connect(config).unwrap_err();
        assert!(matches!(error, ClientError::Connect { .. }));
        assert!(error.to_string().contains("nayuta-does-not-exist-12345"));
    }
}
