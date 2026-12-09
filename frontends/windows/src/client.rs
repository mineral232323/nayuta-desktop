//! Lazy `nayuta-daemon` connection for the Windows text service.
//!
//! The text service lives inside arbitrary host applications, so the daemon connection must never
//! block typing: while [`TsfClient`] cannot reach `nayuta-daemon.exe` every request returns `None`
//! and the caller passes the key through to the application untouched.
//!
//! The daemon binary is resolved from the directory of `nayuta_tsf.dll` itself, because
//! `std::env::current_exe()` inside a TSF DLL reports the *host* executable (`notepad.exe`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_proto::{KeyEvent, SessionId, UiUpdate};

/// Cooldown between connection attempts after a transport failure, so a missing daemon does not
/// add a connection attempt (and its timeout) to every key press.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// File name of the daemon binary shipped next to `nayuta_tsf.dll`.
pub const DAEMON_BIN_FILE: &str = "nayuta-daemon.exe";

/// File name of the settings application shipped next to `nayuta_tsf.dll`.
pub const SETTINGS_BIN_FILE: &str = "nayuta-settings.exe";

/// Client name reported to the daemon in `Hello`.
const CLIENT_NAME: &str = "nayuta-tsf";

/// Connection budget for one request; short enough to stay invisible while typing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// [`NayutaClient`] wrapper that keeps one daemon session alive for the text service.
#[derive(Debug)]
pub struct TsfClient {
    config: ClientConfig,
    client: Option<NayutaClient>,
    session: Option<SessionId>,
    last_attempt: Option<Instant>,
    attempts: u32,
}

impl TsfClient {
    /// Client connecting to the default endpoint, with `daemon_bin` auto-spawned on demand.
    pub fn new(daemon_bin: Option<PathBuf>) -> Self {
        TsfClient {
            config: ClientConfig {
                client_name: CLIENT_NAME.to_string(),
                daemon_bin,
                timeout: CONNECT_TIMEOUT,
                ..ClientConfig::default()
            },
            client: None,
            session: None,
            last_attempt: None,
            attempts: 0,
        }
    }

    /// Client for the daemon shipped next to `nayuta_tsf.dll`.
    pub fn for_module() -> Self {
        TsfClient::new(daemon_bin_near_module())
    }

    /// The resolved client configuration.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Whether a live daemon connection is currently held.
    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    /// How many connection attempts were made; used by tests to prove the cooldown works.
    pub fn connection_attempts(&self) -> u32 {
        self.attempts
    }

    /// Connected client, or `None` while the daemon is unavailable (including during the cooldown
    /// after a failure).
    fn client(&mut self) -> Option<&mut NayutaClient> {
        if self.client.is_some() {
            return self.client.as_mut();
        }
        let now = Instant::now();
        if let Some(last) = self.last_attempt {
            if now.duration_since(last) < RETRY_INTERVAL {
                tracing::trace!(
                    endpoint = %self.config.endpoint,
                    "daemon reconnect cooldown; skipping connection attempt"
                );
                return None;
            }
        }
        self.last_attempt = Some(now);
        self.attempts = self.attempts.saturating_add(1);
        tracing::debug!(
            endpoint = %self.config.endpoint,
            daemon_bin = ?self.config.daemon_bin,
            auto_spawn = self.config.auto_spawn,
            attempt = self.attempts,
            "connecting to nayuta-daemon"
        );
        match NayutaClient::connect_or_spawn(self.config.clone()) {
            Ok(client) => {
                tracing::info!(endpoint = %self.config.endpoint, "connected to nayuta-daemon");
                self.client = Some(client);
                self.client.as_mut()
            }
            Err(error) => {
                tracing::warn!(
                    endpoint = %self.config.endpoint,
                    %error,
                    "nayuta-daemon unavailable; passing keys through"
                );
                self.client = None;
                None
            }
        }
    }

    /// Drops the connection after a transport failure so the next request reconnects (and forgets
    /// the session, which lived on the other side of the dead connection).
    fn drop_client(&mut self) {
        self.client = None;
        self.session = None;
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
                tracing::warn!(
                    endpoint = %self.config.endpoint,
                    %error,
                    "nayuta-daemon request failed; dropping the connection"
                );
                self.drop_client();
                None
            }
        }
    }

    /// The current daemon session, creating one on demand.
    pub fn ensure_session(&mut self) -> Option<SessionId> {
        if let Some(session) = self.session {
            return Some(session);
        }
        let session = self.with_client(|client| client.create_session())?;
        if session == 0 {
            tracing::warn!("daemon returned session id 0; treating the session as unavailable");
            return None;
        }
        tracing::info!(session, "created nayuta-daemon session");
        self.session = Some(session);
        Some(session)
    }

    /// The current daemon session, if one is alive.
    pub fn session(&self) -> Option<SessionId> {
        self.session
    }

    /// Sends one key press.
    pub fn process_key(
        &mut self,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate> {
        let Some(session) = self.ensure_session() else {
            tracing::debug!(key = ?key.code, "process_key: no daemon session");
            return None;
        };
        tracing::debug!(
            session,
            key = ?key.code,
            ?key.modifiers,
            context_chars = surrounding_context.map_or(0, str::len),
            "process_key: sending to nayuta-daemon"
        );
        let update = self.with_client(|client| {
            client.process_key(session, key, surrounding_context, surrounding_context_after)
        });
        match &update {
            Some(update) => tracing::trace!(
                session,
                handled = update.handled,
                preedit_chars = update
                    .preedit
                    .iter()
                    .map(|span| span.text.chars().count())
                    .sum::<usize>(),
                "process_key: update received"
            ),
            None => tracing::debug!(session, key = ?key.code, "process_key: no update"),
        }
        update
    }

    /// Fires the live-conversion timer.
    pub fn trigger_live_convert(
        &mut self,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate> {
        let session = self.ensure_session()?;
        self.with_client(|client| {
            client.trigger_live_convert(session, surrounding_context, surrounding_context_after)
        })
    }

    /// Selects a candidate directly (candidate window click).
    pub fn select_candidate(
        &mut self,
        index: usize,
        surrounding_context: Option<&str>,
        surrounding_context_after: Option<&str>,
    ) -> Option<UiUpdate> {
        let session = self.ensure_session()?;
        self.with_client(|client| {
            client.select_candidate(session, index, surrounding_context, surrounding_context_after)
        })
    }

    /// Reports that the focused application went away.
    pub fn focus_out(&mut self) -> Option<UiUpdate> {
        let session = self.session?;
        self.with_client(|client| client.focus_out(session))
    }

    /// Resets the daemon-side session (keep the connection).
    pub fn reset(&mut self) -> Option<UiUpdate> {
        let session = self.session?;
        self.with_client(|client| client.reset(session))
    }

    /// Destroys the daemon-side session, keeping the connection for the next composition.
    pub fn destroy_session(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let _ = self.with_client(|client| client.destroy_session(session));
    }

    /// Destroys the session and closes the connection (service deactivation).
    pub fn shutdown(&mut self) {
        self.destroy_session();
        self.client = None;
    }
}

impl Default for TsfClient {
    fn default() -> Self {
        TsfClient::for_module()
    }
}

/// Path of `nayuta-daemon.exe` next to this DLL, when it is installed there.
///
/// A TSF DLL cannot use `std::env::current_exe()` (that is the host application), so the path comes
/// from the module handle captured in `DllMain`.
/// Gracefully stops `nayuta-daemon` and lets auto-spawn start a fresh one.
///
/// Runs on a background thread, because a language-bar menu callback must never stall the host's
/// UI thread on a socket round trip. Every error is ignored: a missing or hung daemon simply gets
/// replaced by the next `connect_or_spawn` from the text service.
pub fn restart_daemon_in_background(config: ClientConfig) {
    let _ = std::thread::Builder::new()
        .name("nayuta-daemon-restart".to_string())
        .spawn(move || {
            let mut connect_config = config.clone();
            connect_config.auto_spawn = false;
            if let Ok(mut client) = NayutaClient::connect(connect_config) {
                if let Err(error) = client.shutdown() {
                    tracing::warn!(%error, "nayuta-daemon refused Shutdown during restart");
                }
            }
            // Bring a daemon back immediately so the next keystroke finds one; a failure here is
            // harmless because `TsfClient` also auto-spawns on demand.
            match NayutaClient::connect_or_spawn(config) {
                Ok(_) => {
                    tracing::info!("nayuta-daemon restarted from the language-bar menu");
                }
                Err(error) => {
                    tracing::warn!(%error, "nayuta-daemon could not be restarted");
                }
            }
        });
}

/// Launches `nayuta-settings.exe` next to this DLL without waiting for it.
///
/// A missing binary (or a spawn denied by an AppContainer host) is logged and ignored, so the menu
/// item never fails the TSF callback.
pub fn launch_settings() {
    let Some(bin) = settings_bin_near_module() else {
        tracing::warn!("nayuta-settings.exe was not found next to nayuta_tsf.dll");
        return;
    };
    match std::process::Command::new(&bin).spawn() {
        Ok(_) => tracing::info!(bin = %bin.display(), "launched nayuta-settings"),
        Err(error) => tracing::warn!(
            bin = %bin.display(),
            %error,
            "could not launch nayuta-settings"
        ),
    }
}

/// Path of `nayuta-settings.exe` next to this DLL, when it is installed there.
#[cfg(windows)]
pub fn settings_bin_near_module() -> Option<PathBuf> {
    let module = crate::module_handle()?;
    let dll_path = crate::register::module_path(module)?;
    let dir = std::path::Path::new(&dll_path).parent()?;
    let candidate = dir.join(SETTINGS_BIN_FILE);
    candidate.is_file().then_some(candidate)
}

/// Non-Windows stub: the TSF service only exists on Windows.
#[cfg(not(windows))]
pub fn settings_bin_near_module() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
pub fn daemon_bin_near_module() -> Option<PathBuf> {
    let module = crate::module_handle()?;
    let dll_path = crate::register::module_path(module)?;
    let dir = std::path::Path::new(&dll_path).parent()?;
    let candidate = dir.join(DAEMON_BIN_FILE);
    candidate.is_file().then_some(candidate)
}

/// Non-Windows stub: the TSF service only exists on Windows.
#[cfg(not(windows))]
pub fn daemon_bin_near_module() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unreachable_client() -> TsfClient {
        let mut client = TsfClient::new(None);
        client.config.endpoint = "/tmp/nayuta-tsf-does-not-exist-12345.sock".to_string();
        client.config.auto_spawn = false;
        client.config.timeout = Duration::from_millis(200);
        client
    }

    #[test]
    fn config_carries_the_daemon_binary_and_client_name() {
        let client = TsfClient::new(Some(PathBuf::from("C:/Nayuta/nayuta-daemon.exe")));
        assert_eq!(
            client.config().daemon_bin.as_deref(),
            Some(std::path::Path::new("C:/Nayuta/nayuta-daemon.exe"))
        );
        assert_eq!(client.config().client_name, CLIENT_NAME);
        assert!(!client.is_connected());
    }

    #[test]
    fn unavailable_daemon_returns_none_and_respects_the_retry_cooldown() {
        let mut client = unreachable_client();
        assert!(client.ensure_session().is_none());
        assert_eq!(client.connection_attempts(), 1);
        // A second request inside the cooldown must not attempt another connection.
        assert!(client.process_key(&KeyEvent::ch('a'), None, None).is_none());
        assert_eq!(client.connection_attempts(), 1);
        assert!(!client.is_connected());
        assert!(client.session().is_none());
    }

    #[test]
    fn requests_without_a_session_are_no_ops() {
        let mut client = unreachable_client();
        assert!(client.trigger_live_convert(None, None).is_none());
        assert!(client.select_candidate(0, None, None).is_none());
        assert!(client.focus_out().is_none());
        assert!(client.reset().is_none());
        client.destroy_session();
        client.shutdown();
    }
}
