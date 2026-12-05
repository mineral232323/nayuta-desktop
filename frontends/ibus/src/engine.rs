//! The D-Bus layer: `org.freedesktop.IBus.Factory` and `org.freedesktop.IBus.Engine`.
//!
//! All decision making lives in [`crate::handler`]; this module only forwards method calls, emits
//! the resulting `org.freedesktop.IBus.Engine` signals over the private IBus bus, and runs the
//! one-shot live-conversion timer as a cancellable `tokio` task.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nayuta_client::ClientConfig;
use zbus::names::WellKnownName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::Connection;

use crate::backend::DaemonBackend;
use crate::component;
use crate::events::{EngineEvent, RecordingSink};
use crate::handler::EngineHandler;

/// Bus name the engine owns (`org.freedesktop.IBus.<engine name>`).
pub use crate::component::ENGINE_BUS_NAME;

/// Object path of the factory object.
pub const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";
/// Prefix of the engine objects this process serves.
pub const ENGINE_PATH_PREFIX: &str = "/org/freedesktop/IBus/Engine/nayuta";
/// D-Bus interface of an engine.
pub const ENGINE_INTERFACE: &str = "org.freedesktop.IBus.Engine";
/// D-Bus interface of the factory.
pub const FACTORY_INTERFACE: &str = "org.freedesktop.IBus.Factory";
/// The `ibus-daemon` service name.
pub const IBUS_SERVICE: &str = "org.freedesktop.IBus";
/// Object path of the `ibus-daemon` service.
pub const IBUS_PATH: &str = "/org/freedesktop/IBus";

/// What the engine process needs to start.
#[derive(Debug, Clone, Default)]
pub struct RunConfig {
    /// Explicit `nayuta-daemon` socket path; `None` honours `NAYUTA_SOCKET_PATH`.
    pub socket: Option<String>,
}

/// Errors that stop the engine process.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    BusAddress(#[from] crate::bus::BusError),
    #[error(transparent)]
    Bus(#[from] zbus::Error),
    #[error(transparent)]
    Name(#[from] zbus::names::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// One engine instance: handler plus the connection signals are emitted on.
pub struct EngineCore {
    handler: Mutex<EngineHandler<DaemonBackend, RecordingSink>>,
    connection: Option<Connection>,
    path: OwnedObjectPath,
}

impl std::fmt::Debug for EngineCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineCore")
            .field("path", &self.path)
            .field("connected", &self.connection.is_some())
            .finish()
    }
}

impl EngineCore {
    /// Core for `path`; `connection` is `None` in tests, where events are inspected directly.
    pub fn new(backend: DaemonBackend, path: OwnedObjectPath, connection: Option<Connection>) -> Arc<Self> {
        Arc::new(EngineCore {
            handler: Mutex::new(EngineHandler::new(backend, RecordingSink::new())),
            connection,
            path,
        })
    }

    /// Object path of this engine.
    pub fn path(&self) -> &OwnedObjectPath {
        &self.path
    }

    /// Runs one handler operation and then publishes what it produced.
    async fn after(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut EngineHandler<DaemonBackend, RecordingSink>) -> bool,
    ) -> bool {
        let handled = {
            let mut handler = self.lock();
            operation(&mut handler)
        };
        self.flush().await;
        self.schedule_live_timer();
        handled
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EngineHandler<DaemonBackend, RecordingSink>> {
        self.handler.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Handles `ProcessKeyEvent`.
    pub async fn process_key_event(self: &Arc<Self>, keyval: u32, keycode: u32, state: u32) -> bool {
        // The daemon works on KeySyms only; the hardware keycode carries no extra meaning here.
        let _ = keycode;
        self.after(|handler| handler.process_keyval(keyval, state)).await
    }

    /// Handles `FocusIn`.
    pub async fn focus_in(self: &Arc<Self>) {
        self.after(|handler| {
            handler.focus_in();
            false
        })
        .await;
    }

    /// Handles `FocusOut`.
    pub async fn focus_out(self: &Arc<Self>) {
        self.after(|handler| {
            handler.focus_out();
            false
        })
        .await;
    }

    /// Handles `Reset`.
    pub async fn reset(self: &Arc<Self>) {
        self.after(|handler| {
            handler.reset();
            false
        })
        .await;
    }

    /// Handles `Enable`.
    pub async fn enable(self: &Arc<Self>) {
        self.after(|handler| {
            handler.enable();
            false
        })
        .await;
    }

    /// Handles `Disable`.
    pub async fn disable(self: &Arc<Self>) {
        self.after(|handler| {
            handler.disable();
            false
        })
        .await;
    }

    /// Handles `CandidateClicked`.
    pub async fn candidate_clicked(self: &Arc<Self>, index: u32) -> bool {
        self.after(move |handler| handler.select_candidate(index))
            .await
    }

    /// Handles `PageUp`.
    pub async fn page_up(self: &Arc<Self>) -> bool {
        self.after(EngineHandler::page_up).await
    }

    /// Handles `PageDown`.
    pub async fn page_down(self: &Arc<Self>) -> bool {
        self.after(EngineHandler::page_down).await
    }

    /// Handles `CursorUp`.
    pub async fn cursor_up(self: &Arc<Self>) -> bool {
        self.after(EngineHandler::cursor_up).await
    }

    /// Handles `CursorDown`.
    pub async fn cursor_down(self: &Arc<Self>) -> bool {
        self.after(EngineHandler::cursor_down).await
    }

    /// Handles `SetSurroundingText`.
    pub async fn set_surrounding_text(&self, text: &str, cursor_pos: u32) {
        {
            let mut handler = self.lock();
            handler.set_surrounding_text(text, cursor_pos);
        }
    }

    /// Handles `Destroy`.
    pub async fn destroy(self: &Arc<Self>) {
        {
            let mut handler = self.lock();
            handler.destroy();
        }
        self.flush().await;
        if let Some(connection) = &self.connection {
            let _ = connection
                .object_server()
                .remove::<EngineObject, _>(&self.path)
                .await;
        }
    }

    /// Emits every event the last operation queued.
    async fn flush(&self) {
        let events = {
            let mut handler = self.lock();
            handler.sink_mut().take()
        };
        for event in events {
            let _ = self.emit(event).await;
        }
    }

    async fn emit(&self, event: EngineEvent) -> zbus::Result<()> {
        let Some(connection) = &self.connection else {
            return Ok(());
        };
        let path = self.path.as_str();
        match event {
            EngineEvent::CommitText(text) => {
                connection
                    .emit_signal(None::<&str>, path, ENGINE_INTERFACE, "CommitText", &(text.to_value(),))
                    .await
            }
            EngineEvent::ShowPreeditText => {
                connection
                    .emit_signal(None::<&str>, path, ENGINE_INTERFACE, "ShowPreeditText", &())
                    .await
            }
            EngineEvent::UpdatePreeditText {
                text,
                cursor_pos,
                visible,
            } => {
                connection
                    .emit_signal(
                        None::<&str>,
                        path,
                        ENGINE_INTERFACE,
                        "UpdatePreeditText",
                        &(text.to_value(), cursor_pos, visible),
                    )
                    .await
            }
            EngineEvent::HidePreeditText => {
                connection
                    .emit_signal(None::<&str>, path, ENGINE_INTERFACE, "HidePreeditText", &())
                    .await
            }
            EngineEvent::UpdateAuxiliaryText { text, visible } => {
                connection
                    .emit_signal(
                        None::<&str>,
                        path,
                        ENGINE_INTERFACE,
                        "UpdateAuxiliaryText",
                        &(text.to_value(), visible),
                    )
                    .await
            }
            EngineEvent::HideAuxiliaryText => {
                connection
                    .emit_signal(None::<&str>, path, ENGINE_INTERFACE, "HideAuxiliaryText", &())
                    .await
            }
            EngineEvent::UpdateLookupTable { table, visible } => {
                connection
                    .emit_signal(
                        None::<&str>,
                        path,
                        ENGINE_INTERFACE,
                        "UpdateLookupTable",
                        &(table.to_value(), visible),
                    )
                    .await
            }
            EngineEvent::HideLookupTable => {
                connection
                    .emit_signal(None::<&str>, path, ENGINE_INTERFACE, "HideLookupTable", &())
                    .await
            }
        }
    }

    /// Runs the one-shot live-conversion timer, if the last update armed one.
    fn schedule_live_timer(self: &Arc<Self>) {
        let Some(request) = ({
            let handler = self.lock();
            handler.live_request()
        }) else {
            return;
        };
        let core = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(u64::from(request.after_ms))).await;
            {
                let mut handler = core.lock();
                handler.on_live_timer(request.generation);
            }
            core.flush().await;
            core.schedule_live_timer();
        });
    }
}

/// `org.freedesktop.IBus.Engine` implementation.
#[derive(Debug, Clone)]
pub struct EngineObject {
    core: Arc<EngineCore>,
}

impl EngineObject {
    /// Object serving `core`.
    pub fn new(core: Arc<EngineCore>) -> Self {
        EngineObject { core }
    }
}

/// The UTF-8 text of an `IBusText` variant argument.
///
/// Upstream sends `IBusText` as a GVariant `(sa{sv}sv)` whose third member is the string, wrapped in
/// the `v` that the method signature declares. Anything else (including a variant in a variant) is
/// ignored instead of being misinterpreted.
pub fn ibus_text(value: &Value<'_>) -> Option<String> {
    // A nested variant is malformed here, but unwrapping keeps the engine usable.
    let mut value = value;
    while let Value::Value(inner) = value {
        value = inner;
    }
    let Value::Structure(structure) = value else {
        return None;
    };
    match structure.fields().get(2)? {
        Value::Str(text) => Some(text.to_string()),
        _ => None,
    }
}

#[zbus::interface(name = "org.freedesktop.IBus.Engine")]
impl EngineObject {
    #[zbus(name = "ProcessKeyEvent")]
    async fn process_key_event(&self, keyval: u32, keycode: u32, state: u32) -> bool {
        self.core.process_key_event(keyval, keycode, state).await
    }

    #[zbus(name = "FocusIn")]
    async fn focus_in(&self) {
        self.core.focus_in().await;
    }

    #[zbus(name = "FocusOut")]
    async fn focus_out(&self) {
        self.core.focus_out().await;
    }

    #[zbus(name = "Reset")]
    async fn reset(&self) {
        self.core.reset().await;
    }

    #[zbus(name = "Enable")]
    async fn enable(&self) {
        self.core.enable().await;
    }

    #[zbus(name = "Disable")]
    async fn disable(&self) {
        self.core.disable().await;
    }

    #[zbus(name = "Destroy")]
    async fn destroy(&self) {
        self.core.destroy().await;
    }

    // Upstream `org.freedesktop.IBus.Engine` declares these methods as returning nothing: a
    // non-void reply makes `ibus-daemon` fail the call.
    #[zbus(name = "CandidateClicked")]
    async fn candidate_clicked(&self, index: u32, button: u32, state: u32) {
        let _ = (button, state);
        self.core.candidate_clicked(index).await;
    }

    #[zbus(name = "PageUp")]
    async fn page_up(&self) {
        self.core.page_up().await;
    }

    #[zbus(name = "PageDown")]
    async fn page_down(&self) {
        self.core.page_down().await;
    }

    #[zbus(name = "CursorUp")]
    async fn cursor_up(&self) {
        self.core.cursor_up().await;
    }

    #[zbus(name = "CursorDown")]
    async fn cursor_down(&self) {
        self.core.cursor_down().await;
    }

    /// Upstream signature: `SetSurroundingText(v text, u cursor_pos, u anchor_pos)`.
    #[zbus(name = "SetSurroundingText")]
    async fn set_surrounding_text(&self, text: OwnedValue, cursor_pos: u32, anchor_pos: u32) {
        let _ = anchor_pos;
        match ibus_text(&text) {
            Some(text) => self.core.set_surrounding_text(&text, cursor_pos).await,
            None => tracing::warn!("SetSurroundingText without an IBusText payload"),
        }
    }
}

/// Shared state of the factory object.
#[derive(Debug)]
struct FactoryState {
    config: ClientConfig,
    next: AtomicU32,
    connection: Mutex<Option<Connection>>,
}

/// `org.freedesktop.IBus.Factory` implementation.
#[derive(Debug, Clone)]
pub struct FactoryObject {
    state: Arc<FactoryState>,
}

impl FactoryObject {
    /// Factory creating engines backed by `config`.
    pub fn new(config: ClientConfig) -> Self {
        FactoryObject {
            state: Arc::new(FactoryState {
                config,
                next: AtomicU32::new(0),
                connection: Mutex::new(None),
            }),
        }
    }

    fn connection(&self) -> Option<Connection> {
        self.state
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Gives the factory the connection it serves engine objects on.
    pub fn attach(&self, connection: Connection) {
        *self
            .state
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(connection);
    }
}

#[zbus::interface(name = "org.freedesktop.IBus.Factory")]
impl FactoryObject {
    #[zbus(name = "CreateEngine")]
    async fn create_engine(&self, name: String) -> OwnedObjectPath {
        let index = self.state.next.fetch_add(1, Ordering::SeqCst);
        let path = OwnedObjectPath::try_from(format!("{ENGINE_PATH_PREFIX}/{index}"))
            .expect("engine paths are always valid object paths");
        let connection = self.connection();
        let core = EngineCore::new(
            DaemonBackend::new(self.state.config.clone()),
            path.clone(),
            connection.clone(),
        );
        if let Some(connection) = connection {
            if let Err(error) = connection
                .object_server()
                .at(path.clone(), EngineObject::new(core))
                .await
            {
                tracing::warn!(%error, "cannot serve the engine object");
            }
        }
        tracing::info!(engine = %name, path = %path.as_str(), "created engine");
        path
    }
}

/// Connects to `ibus-daemon`, serves the factory and waits until the process is interrupted.
///
/// `ibus-daemon --ibus` launches this binary, so acquiring the engine bus name and serving
/// `/org/freedesktop/IBus/Factory` is all that is needed. `org.freedesktop.IBus.RegisterComponent`
/// takes an `IBusComponent` GVariant and belongs to component setup, not to the engine process.
pub async fn run(config: RunConfig) -> Result<(), EngineError> {
    let address = crate::bus::address()?;
    tracing::info!(%address, "connecting to the IBus private bus");
    let daemon_config = match config.socket.as_deref() {
        Some(socket) => ClientConfig {
            endpoint: socket.to_string(),
            ..ClientConfig::default()
        },
        None => ClientConfig::default(),
    };
    let factory = FactoryObject::new(daemon_config);
    let connection = zbus::connection::Builder::address(address.as_str())?
        .name(WellKnownName::try_from(component::ENGINE_BUS_NAME)?)?
        .serve_at(FACTORY_PATH, factory.clone())?
        .build()
        .await?;
    // The factory serves the engine objects it is asked for, so it needs the connection; the
    // builder cannot hand it out while it runs, hence the attach right after `build`.
    factory.attach(connection.clone());

    tracing::info!(name = component::ENGINE_BUS_NAME, "nayuta IBus engine ready");
    tokio::signal::ctrl_c().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::IBusText;

    #[test]
    fn a_surrounding_text_variant_yields_its_string() {
        let text = IBusText::new("今日は");
        let value = text.to_value();
        assert_eq!(ibus_text(&value).as_deref(), Some("今日は"));
    }

    #[test]
    fn nested_variants_are_still_understood() {
        // Defensive: a frontend that double-wraps the argument must not lose the text.
        let value = Value::Value(Box::new(IBusText::new("きょう").to_value()));
        assert_eq!(ibus_text(&value).as_deref(), Some("きょう"));
    }

    #[test]
    fn non_text_payloads_are_rejected() {
        assert_eq!(ibus_text(&Value::from("きょう")), None);
        assert_eq!(ibus_text(&Value::from(7u32)), None);
        // An IBusAttrList has an array where IBusText has the string.
        assert_eq!(
            ibus_text(&crate::types::IBusAttrList::default().to_value()),
            None
        );
    }
}
