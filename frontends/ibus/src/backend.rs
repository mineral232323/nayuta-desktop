//! Transport between the IBus engine and `nayuta-daemon`.
//!
//! The engine only talks to a [`Backend`]. The production backend wraps `nayuta-client`; unit
//! tests substitute a mock so the whole key/render pipeline runs without a daemon.

use std::time::{Duration, Instant};

use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_proto::keymap::Keymap;
use nayuta_proto::{InputMode, KeyEvent, SessionId, UiUpdate};

/// How long to wait before retrying a failed connection, so a missing daemon does not add a
/// connection attempt to every single key press.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// The daemon operations the engine needs.
pub trait Backend {
    /// Creates a session; `None` when the daemon is unreachable.
    fn create_session(&mut self) -> Option<SessionId>;

    /// Destroys a session.
    fn destroy_session(&mut self, session: SessionId);

    /// Sends one key press.
    fn process_key(
        &mut self,
        session: SessionId,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate>;

    /// Fires the live-conversion timer.
    fn trigger_live_convert(
        &mut self,
        session: SessionId,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate>;

    /// Selects a candidate directly (mouse click).
    fn select_candidate(
        &mut self,
        session: SessionId,
        index: usize,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate>;

    /// Reports that the focused application went away.
    fn focus_out(&mut self, session: SessionId) -> Option<UiUpdate>;

    /// Resets the session.
    fn reset(&mut self, session: SessionId) -> Option<UiUpdate>;

    /// Switches the session's input mode (半角/全角, 英数/かな …).
    fn set_input_mode(&mut self, session: SessionId, mode: InputMode) -> Option<UiUpdate>;

    /// The user's mode-key map (`NayutaConfig::keymap`), fetched from the daemon.
    ///
    /// The frontend never reads `config.toml` on its own: the daemon owns the file, sanitises it,
    /// and is the only side that can be authoritative when the file changes.
    fn keymap(&mut self) -> Option<Keymap>;
}

/// [`Backend`] backed by `nayuta-client`.
///
/// Connection failures are never fatal: the engine passes the key through and the next request
/// retries once the retry interval elapsed.
#[derive(Debug)]
pub struct DaemonBackend {
    config: ClientConfig,
    client: Option<NayutaClient>,
    last_attempt: Option<Instant>,
}

impl DaemonBackend {
    /// Backend for `config`. The connect timeout is capped so a missing daemon cannot stall a
    /// key press for long.
    pub fn new(config: ClientConfig) -> Self {
        DaemonBackend {
            config: ClientConfig {
                timeout: config.timeout.min(Duration::from_secs(2)),
                ..config
            },
            client: None,
            last_attempt: None,
        }
    }

    /// Backend for an explicit socket path; `None` uses `NAYUTA_SOCKET_PATH` or the per-user
    /// default endpoint.
    pub fn for_socket(socket: Option<&str>) -> Self {
        let config = match socket {
            Some(socket) => ClientConfig {
                endpoint: socket.to_string(),
                ..ClientConfig::default()
            },
            None => ClientConfig::default(),
        };
        DaemonBackend::new(config)
    }

    /// A connected client, or `None` while the daemon is unavailable.
    fn client(&mut self) -> Option<&mut NayutaClient> {
        if self.client.is_some() {
            return self.client.as_mut();
        }
        let now = Instant::now();
        if let Some(last) = self.last_attempt {
            if now.duration_since(last) < RETRY_INTERVAL {
                return None;
            }
        }
        self.last_attempt = Some(now);
        match NayutaClient::connect_or_spawn(self.config.clone()) {
            Ok(client) => {
                tracing::info!(endpoint = %self.config.endpoint, "connected to nayuta-daemon");
                self.client = Some(client);
                self.client.as_mut()
            }
            Err(error) => {
                tracing::debug!(%error, "nayuta-daemon unavailable; passing keys through");
                None
            }
        }
    }

    /// Drops the client after a transport failure so the next request reconnects.
    fn drop_client(&mut self) {
        self.client = None;
        self.last_attempt = Some(Instant::now());
    }

    fn with_client<T>(
        &mut self,
        body: impl FnOnce(&mut NayutaClient) -> Result<T, nayuta_client::ClientError>,
    ) -> Option<T> {
        let client = self.client()?;
        match body(client) {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::debug!(%error, "nayuta-daemon request failed");
                self.drop_client();
                None
            }
        }
    }
}

impl Backend for DaemonBackend {
    fn create_session(&mut self) -> Option<SessionId> {
        let session = self.with_client(|client| client.create_session())?;
        (session != 0).then_some(session)
    }

    fn destroy_session(&mut self, session: SessionId) {
        let _ = self.with_client(|client| client.destroy_session(session));
    }

    fn process_key(
        &mut self,
        session: SessionId,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate> {
        self.with_client(|client| {
            client.process_key(session, key, surrounding_context, surrounding_context_after)
        })
    }

    fn trigger_live_convert(
        &mut self,
        session: SessionId,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate> {
        self.with_client(|client| {
            client.trigger_live_convert(session, surrounding_context, surrounding_context_after)
        })
    }

    fn select_candidate(
        &mut self,
        session: SessionId,
        index: usize,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate> {
        self.with_client(|client| {
            client.select_candidate(session, index, surrounding_context, surrounding_context_after)
        })
    }

    fn focus_out(&mut self, session: SessionId) -> Option<UiUpdate> {
        self.with_client(|client| client.focus_out(session))
    }

    fn reset(&mut self, session: SessionId) -> Option<UiUpdate> {
        self.with_client(|client| client.reset(session))
    }

    fn set_input_mode(&mut self, session: SessionId, mode: InputMode) -> Option<UiUpdate> {
        self.with_client(|client| client.set_input_mode(session, mode))
    }

    fn keymap(&mut self) -> Option<Keymap> {
        self.with_client(|client| client.get_config().map(|config| config.keymap))
    }
}
