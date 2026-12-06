//! Daemon-fed cache of the user's settings the key path needs: the mode-switch keymap and the
//! per-application exclusion list.
//!
//! # Why a cache instead of reading `config.toml`
//!
//! A TSF text service runs inside the host application's process, which on Windows 11 may be an
//! AppContainer (Notepad, Edge, and anything else packaged as MSIX). An AppContainer has no read
//! access to `%APPDATA%\\nayuta\\config.toml` — it sees a redirected, empty directory — so reading
//! the file from here would silently fall back to the defaults for exactly the applications users
//! try first. The daemon *can* read it, and its named pipe is already ACL'd for AppContainer
//! (`crates/nayuta-daemon/src/windows_acl.rs:12`, `APPCONTAINER_PIPE_SDDL`), so the keymap is
//! fetched with `GetConfig` instead.
//!
//! # Why a thread instead of a synchronous fetch
//!
//! The TSF callbacks (`Activate`, `OnSetFocus`, `OnTestKeyDown`) run on the host's STA thread and
//! must not block: a `GetConfig` costs a socket round trip with a 2 s timeout
//! (`frontends/windows/src/client.rs`, `CONNECT_TIMEOUT`), which would freeze focus changes. So
//! [`KeymapCache`] serves keystrokes from memory ([`KeymapCache::current`]) and a background
//! thread refreshes it — immediately on start, and then every [`REFRESH_INTERVAL`] so a settings
//! change reaches the text service without restarting the host application.
//!
//! # Failure behaviour
//!
//! Every failure keeps the previously cached keymap, which at worst means the defaults: a missing
//! daemon must never make typing stop working, and must never make Japanese input unreachable
//! (a keymap is total by construction — see [`Keymap::repair`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_proto::exclusion::AppExclusions;
use nayuta_proto::keymap::Keymap;

/// How often the background thread re-reads the keymap from the daemon.
///
/// Long enough to be invisible (one short socket request per minute), short enough that editing a
/// key binding in `nayuta-settings` takes effect while the editor stays open.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// Connection budget for one refresh; larger than the typing path because it runs off-thread.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(2);

/// How long `Deactivate` waits for the refresh thread before letting it finish on its own.
///
/// This runs on the host's UI thread while the user is switching applications, so it cannot wait
/// for a full [`REFRESH_TIMEOUT`]: a blocked daemon would freeze Alt+Tab. The loop checks the stop
/// flag every 100 ms, so joining normally takes well under this bound.
pub const SHUTDOWN_GRACE: Duration = Duration::from_millis(250);

/// Client name reported for these short-lived refresh connections.
const CLIENT_NAME: &str = "nayuta-tsf-keymap";

/// The parts of `NayutaConfig` the key path consults, as last fetched from the daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CachedSettings {
    /// Mode-switch bindings.
    pub keymap: Keymap,
    /// Applications the IME must leave alone.
    pub exclusions: AppExclusions,
}

/// Settings of the running text service, refreshed from the daemon in the background.
///
/// Cloning is cheap (one `Arc`). `current()` is what the key path calls and costs one read lock —
/// both the keymap and the exclusion list come from the same snapshot, so a keystroke can never
/// see a half-updated pair (for example a new keymap with the old exclusions).
#[derive(Debug, Clone)]
pub struct KeymapCache {
    inner: Arc<RwLock<CachedSettings>>,
    generation: Arc<AtomicU64>,
}

impl KeymapCache {
    /// Cache holding `Keymap::default()`, with no background thread.
    ///
    /// This is what the text service uses before it is attached to a thread, and what tests use.
    pub fn new() -> Self {
        KeymapCache {
            inner: Arc::new(RwLock::new(CachedSettings::default())),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Cache seeded with an explicit keymap, with no background thread.
    pub fn with_keymap(keymap: Keymap) -> Self {
        KeymapCache {
            inner: Arc::new(RwLock::new(CachedSettings {
                keymap,
                ..CachedSettings::default()
            })),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Cache seeded with an explicit set of settings, with no background thread.
    pub fn with_settings(settings: CachedSettings) -> Self {
        KeymapCache {
            inner: Arc::new(RwLock::new(settings)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Monotonic counter bumped whenever the cached keymap or exclusions change.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The keymap to use for the next keystroke.
    ///
    /// Never blocks on I/O and never fails: a poisoned lock falls back to the defaults rather than
    /// making the text service unusable.
    pub fn current(&self) -> Keymap {
        self.settings().keymap
    }

    /// The exclusion list to use for the focused window.
    pub fn exclusions(&self) -> AppExclusions {
        self.settings().exclusions
    }

    /// One consistent snapshot of everything the key path needs.
    pub fn settings(&self) -> CachedSettings {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the cached keymap; returns whether it differed from the previous one.
    ///
    /// A caller that only wants to log actual changes (the refresh thread does) can use the
    /// return value instead of comparing keymaps itself.
    pub fn store(&self, keymap: Keymap) -> bool {
        let mut settings = self.settings();
        settings.keymap = keymap;
        self.store_settings(settings)
    }

    /// Replaces the cached settings; returns whether anything differed.
    pub fn store_settings(&self, settings: CachedSettings) -> bool {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard == settings {
            return false;
        }
        *guard = settings;
        self.generation.fetch_add(1, Ordering::Release);
        true
    }

    /// Reads the keymap from `client`, falling back to the cache on any error.
    ///
    /// Returns `true` when the cached keymap changed.
    pub fn refresh_from(&self, client: &mut NayutaClient) -> bool {
        match client.get_config() {
            Ok(config) => {
                let config = config.sanitized();
                self.store_settings(CachedSettings {
                    keymap: config.keymap,
                    exclusions: config.exclusions,
                })
            }
            Err(error) => {
                tracing::debug!(%error, "keymap refresh failed; keeping the cached keymap");
                false
            }
        }
    }

    /// Starts the background refresh thread.
    ///
    /// The thread owns a clone of the cache and stops as soon as `stop` is set (see
    /// [`StopFlag`]); the text service calls this from `Activate` and sets the flag from
    /// `Deactivate`, so no thread outlives the service. A failed spawn is logged and ignored —
    /// the cache then simply keeps whatever it holds.
    pub fn spawn_refresh(&self, config: ClientConfig) -> Option<RefreshHandle> {
        self.spawn_refresh_with_notify(config, None)
    }

    /// Starts the background refresh thread, invoking `on_change` off-thread whenever the cached
    /// keymap or exclusion list updates.
    pub fn spawn_refresh_with_notify(
        &self,
        config: ClientConfig,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Option<RefreshHandle> {
        let cache = self.clone();
        let stop = StopFlag::new();
        let stop_for_thread = stop.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("nayuta-keymap-refresh".to_string())
            .spawn(move || {
                let mut connect_config = config;
                connect_config.client_name = CLIENT_NAME.to_string();
                connect_config.timeout = REFRESH_TIMEOUT;
                // The typing path owns auto-spawn; a refresh must never start a daemon on its own
                // (that would make a keystroke-less host spawn processes in the background).
                connect_config.auto_spawn = false;
                refresh_loop(
                    &cache,
                    connect_config,
                    &stop_for_thread,
                    on_change.as_deref(),
                );
                // Announces that the thread is done, so `shutdown` can wait with a bound.
                let _ = done_tx.send(());
            });
        match thread {
            Ok(thread) => Some(RefreshHandle {
                stop,
                done: done_rx,
                thread: Some(thread),
            }),
            Err(error) => {
                tracing::warn!(%error, "could not start the keymap refresh thread");
                None
            }
        }
    }
}

impl Default for KeymapCache {
    fn default() -> Self {
        KeymapCache::new()
    }
}

#[derive(Debug, Default)]
struct FlagState {
    stopped: bool,
    refresh_requested: bool,
}

#[derive(Debug, Default)]
struct FlagInner {
    state: Mutex<FlagState>,
    wake: Condvar,
}

/// Stop and immediate-refresh flag shared with the refresh thread.
#[derive(Debug, Clone)]
pub struct StopFlag(Arc<FlagInner>);

impl StopFlag {
    /// A flag that is not yet set.
    pub fn new() -> Self {
        StopFlag(Arc::new(FlagInner::default()))
    }

    /// Asks the thread to stop; it wakes immediately from any wait and exits.
    pub fn stop(&self) {
        let mut guard = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.stopped = true;
        self.0.wake.notify_all();
    }

    /// Wakes the thread immediately to re-fetch settings (for example on window focus).
    pub fn trigger_refresh(&self) {
        let mut guard = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.refresh_requested = true;
        self.0.wake.notify_all();
    }

    /// Whether a stop was requested.
    pub fn is_stopped(&self) -> bool {
        self.0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stopped
    }
}

impl Default for StopFlag {
    fn default() -> Self {
        StopFlag::new()
    }
}

/// Handle of a running refresh thread; stops it on drop.
#[derive(Debug)]
pub struct RefreshHandle {
    stop: StopFlag,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl RefreshHandle {
    /// Requests an immediate background refresh without blocking the caller.
    pub fn trigger(&self) {
        self.stop.trigger_refresh();
    }

    /// Stops the thread and waits up to [`SHUTDOWN_GRACE`] for it.
    ///
    /// Called from `Deactivate`, which runs on the host's UI thread while the user switches
    /// applications: waiting for a request that is stuck against a wedged daemon would make the
    /// switch visibly hitch, so a thread that misses the grace period is left to exit on its own.
    /// That is safe because it owns only a clone of the cache and never touches TSF objects.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.stop();
        if self.thread.is_none() {
            return;
        }
        match self.done.recv_timeout(SHUTDOWN_GRACE) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                // Finished, or panicked: either way the join below returns at once.
                if let Some(thread) = self.thread.take() {
                    let _ = thread.join();
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // Still inside a request; drop the handle and let it finish unobserved.
                let _ = self.thread.take();
                tracing::debug!("keymap refresh thread outlived the shutdown grace period");
            }
        }
    }
}

impl Drop for RefreshHandle {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// One connection, then a sleep/refresh cycle until `stop` is set.
///
/// Kept as a free function so a test can drive it with a short interval instead of spawning a real
/// thread, and so the loop has no hidden state of its own.
fn refresh_loop(
    cache: &KeymapCache,
    config: ClientConfig,
    stop: &StopFlag,
    on_change: Option<&(dyn Fn() + Send + Sync)>,
) {
    let mut attempt = 0u32;
    while !stop.is_stopped() {
        match NayutaClient::connect(config.clone()) {
            Ok(mut client) => {
                attempt = 0;
                if cache.refresh_from(&mut client) {
                    log_settings_refresh(cache);
                    if let Some(notify) = on_change {
                        notify();
                    }
                }
                // Keep the connection open for the next cycle instead of reconnecting: the daemon
                // allows several connections, but one per minute per host would be wasteful.
                while !stop.is_stopped() {
                    if sleep_unless_stopped(REFRESH_INTERVAL, stop) {
                        break;
                    }
                    if cache.refresh_from(&mut client) {
                        log_settings_refresh(cache);
                        if let Some(notify) = on_change {
                            notify();
                        }
                    }
                }
            }
            Err(error) => {
                // Back off gently: 1 s, 2 s, 4 s, … capped at the refresh interval, so a host that
                // stays up without a daemon does not spin on connection attempts. An explicit
                // `trigger_refresh()` (e.g. focus gain after settings launched the daemon) wakes
                // early and retries immediately.
                attempt = attempt.saturating_add(1);
                let backoff = backoff_delay(attempt);
                tracing::debug!(
                    %error,
                    attempt,
                    backoff_ms = backoff.as_millis() as u64,
                    "keymap refresh could not reach nayuta-daemon"
                );
                if sleep_unless_stopped(backoff, stop) {
                    break;
                }
            }
        }
    }
}

/// Logs a settings refresh, naming both halves so a bug report shows what arrived.
fn log_settings_refresh(cache: &KeymapCache) {
    let settings = cache.settings();
    tracing::info!(
        bindings = settings.keymap.bindings.len(),
        exclusions = settings.exclusions.apps.len(),
        "settings updated from nayuta-daemon"
    );
}

/// Delay before the next connection attempt after `attempt` consecutive failures.
fn backoff_delay(attempt: u32) -> Duration {
    let seconds = 1u64 << attempt.saturating_sub(1).min(6);
    Duration::from_secs(seconds.min(REFRESH_INTERVAL.as_secs()))
}

/// Waits up to `delay`, returning early if a stop or refresh was requested; returns `true` when
/// stopping.
fn sleep_unless_stopped(delay: Duration, stop: &StopFlag) -> bool {
    let deadline = Instant::now() + delay;
    let mut guard = stop
        .0
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        if guard.stopped {
            return true;
        }
        if guard.refresh_requested {
            guard.refresh_requested = false;
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let (next, result) = stop
            .0
            .wake
            .wait_timeout(guard, deadline.saturating_duration_since(now))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next;
        if result.timed_out() && !guard.stopped && !guard.refresh_requested {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nayuta_proto::keymap::{Action, Binding, Chord, KeyName};

    fn keymap_with_ctrl_space() -> Keymap {
        let mut keymap = Keymap::default();
        keymap.bindings.insert(
            0,
            Binding {
                chord: Chord::ctrl(KeyName::Space),
                action: Action::ToggleOpen,
            },
        );
        keymap
    }

    #[test]
    fn a_new_cache_serves_the_default_keymap() {
        let cache = KeymapCache::new();
        assert_eq!(cache.current(), Keymap::default());
        assert_eq!(KeymapCache::default().current(), Keymap::default());
    }

    #[test]
    fn store_reports_only_actual_changes() {
        let cache = KeymapCache::new();
        assert_eq!(cache.generation(), 0);
        assert!(!cache.store(Keymap::default()));
        assert_eq!(cache.generation(), 0);
        let custom = keymap_with_ctrl_space();
        assert!(cache.store(custom.clone()));
        assert_eq!(cache.generation(), 1);
        assert_eq!(cache.current(), custom);
        assert!(!cache.store(custom));
        assert_eq!(cache.generation(), 1);
    }

    #[test]
    fn trigger_refresh_wakes_sleep_immediately() {
        let stop = StopFlag::new();
        let wake = stop.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            wake.trigger_refresh();
        });
        let started = std::time::Instant::now();
        let stopped = sleep_unless_stopped(Duration::from_secs(30), &stop);
        thread.join().expect("trigger thread");
        assert!(!stopped);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "trigger_refresh must wake the wait promptly"
        );
    }

    #[test]
    fn exclusions_and_keymap_come_from_one_snapshot() {
        let cache = KeymapCache::new();
        assert!(cache.exclusions().apps.is_empty());
        let custom = CachedSettings {
            keymap: keymap_with_ctrl_space(),
            exclusions: AppExclusions::from_patterns(["game.exe"]),
        };
        assert!(cache.store_settings(custom.clone()));
        assert!(
            !cache.store_settings(custom.clone()),
            "no change, no update"
        );
        let snapshot = cache.settings();
        assert_eq!(snapshot, custom);
        assert_eq!(cache.current(), custom.keymap);
        assert_eq!(cache.exclusions(), custom.exclusions);
        assert!(cache.exclusions().excludes("game.exe", None));

        // Storing a keymap alone keeps the exclusions.
        assert!(!cache.store(custom.keymap.clone()));
        assert_eq!(cache.exclusions(), custom.exclusions);
    }

    #[test]
    fn with_keymap_seeds_the_cache() {
        let custom = keymap_with_ctrl_space();
        assert_eq!(KeymapCache::with_keymap(custom.clone()).current(), custom);
    }

    #[test]
    fn cloning_shares_the_same_keymap() {
        // The refresh thread holds a clone; a key path holding another must see the update.
        let cache = KeymapCache::new();
        let seen_by_service = cache.clone();
        let custom = keymap_with_ctrl_space();
        assert!(cache.store(custom.clone()));
        assert_eq!(seen_by_service.current(), custom);
    }

    #[test]
    fn refresh_from_keeps_the_cache_when_the_daemon_is_missing() {
        // No daemon at this endpoint, auto-spawn off: refresh must fail quietly and change nothing.
        let cache = KeymapCache::with_keymap(keymap_with_ctrl_space());
        let config = ClientConfig {
            client_name: CLIENT_NAME.to_string(),
            endpoint: "/tmp/nayuta-keymap-cache-does-not-exist-98765.sock".to_string(),
            auto_spawn: false,
            timeout: Duration::from_millis(200),
            ..ClientConfig::default()
        };
        let mut client = match NayutaClient::connect(config) {
            Ok(client) => client,
            Err(_) => {
                // Not even connectable, which is the point: the cache is untouched.
                assert_eq!(cache.current(), keymap_with_ctrl_space());
                return;
            }
        };
        assert!(!cache.refresh_from(&mut client));
        assert_eq!(cache.current(), keymap_with_ctrl_space());
    }

    #[test]
    fn backoff_grows_then_saturates() {
        assert_eq!(backoff_delay(1), Duration::from_secs(1));
        assert_eq!(backoff_delay(2), Duration::from_secs(2));
        assert_eq!(backoff_delay(3), Duration::from_secs(4));
        assert_eq!(backoff_delay(7), REFRESH_INTERVAL);
        // Huge attempt counts must not overflow the shift.
        assert_eq!(backoff_delay(u32::MAX), REFRESH_INTERVAL);
    }

    #[test]
    fn sleep_unless_stopped_returns_early() {
        let stop = StopFlag::new();
        stop.stop();
        let started = std::time::Instant::now();
        assert!(sleep_unless_stopped(Duration::from_secs(30), &stop));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a stop request must not wait for the whole delay"
        );
    }

    #[test]
    fn stop_flag_is_shared_with_clones() {
        let stop = StopFlag::new();
        let clone = stop.clone();
        assert!(!clone.is_stopped());
        stop.stop();
        assert!(clone.is_stopped());
    }

    #[test]
    fn shutdown_returns_within_the_grace_period() {
        // A thread that has already stopped still has to be joined quickly on the UI thread.
        let cache = KeymapCache::new();
        let stop = StopFlag::new();
        stop.stop();
        let (done_tx, done_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _ = done_tx.send(());
        });
        let mut handle = RefreshHandle {
            stop: StopFlag::new(),
            done: done_rx,
            thread: Some(thread),
        };
        let started = std::time::Instant::now();
        handle.stop_and_join();
        assert!(started.elapsed() < SHUTDOWN_GRACE);
        assert!(handle.thread.is_none());
        let _ = cache;
    }

    #[test]
    fn shutdown_gives_up_on_a_stuck_thread() {
        // Stand-in for a refresh thread blocked in a request against a wedged daemon.
        let (done_tx, done_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            let _ = done_tx.send(());
        });
        let mut handle = RefreshHandle {
            stop: StopFlag::new(),
            done: done_rx,
            thread: Some(thread),
        };
        let started = std::time::Instant::now();
        handle.stop_and_join();
        assert!(
            started.elapsed() < SHUTDOWN_GRACE + Duration::from_millis(250),
            "shutdown must not wait for a stuck thread"
        );
        assert!(
            handle.thread.is_none(),
            "the handle is detached, not joined"
        );
    }

    #[test]
    fn refresh_loop_exits_promptly_on_stop() {
        // Drive the loop with a missing daemon: it must back off and, when stopped, join quickly.
        let cache = KeymapCache::new();
        let config = ClientConfig {
            client_name: CLIENT_NAME.to_string(),
            endpoint: "/tmp/nayuta-keymap-loop-does-not-exist-98765.sock".to_string(),
            auto_spawn: false,
            timeout: Duration::from_millis(100),
            ..ClientConfig::default()
        };
        let stop = StopFlag::new();
        let stop_for_loop = stop.clone();
        let thread =
            std::thread::spawn(move || refresh_loop(&cache, config, &stop_for_loop, None));
        std::thread::sleep(Duration::from_millis(150));
        stop.stop();
        let started = std::time::Instant::now();
        thread.join().expect("refresh thread");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
