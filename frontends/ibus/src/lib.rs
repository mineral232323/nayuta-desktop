//! # nayuta-ibus
//!
//! Pure-Rust IBus engine for `nayuta-daemon`, without a C `libibus` dependency.
//!
//! The engine is a "dumb frontend" (`docs/ARCHITECTURE.md` §2): it normalises IBus key events,
//! forwards them to the daemon, and renders the returned `UiUpdate` as IBus D-Bus signals.
//!
//! * [`keysym`] — X11 KeySym + IBus modifier mask to [`nayuta_proto::KeyEvent`]
//! * [`types`] — `IBusText`, `IBusAttrList`, `IBusAttribute`, `IBusLookupTable` GVariant wire types
//! * [`handler`] — the engine state machine, testable without a bus or a daemon
//! * [`engine`] — `org.freedesktop.IBus.Factory` / `org.freedesktop.IBus.Engine` over `zbus`
//! * [`bus`] — IBus private bus address discovery
//! * [`component`] — the IBus component descriptor (`data/nayuta.xml`)

pub mod backend;
pub mod bus;
pub mod component;
pub mod engine;
pub mod events;
pub mod handler;
pub mod keysym;
pub mod types;

pub use backend::{Backend, DaemonBackend};
pub use events::{EngineEvent, EventSink, RecordingSink};
pub use handler::{EngineHandler, LiveRequest, MAX_SURROUNDING_CHARS};
pub use types::{IBusAttrList, IBusAttribute, IBusLookupTable, IBusText};
