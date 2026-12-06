//! # nayuta-proto
//!
//! Wire protocol shared by `nayuta-daemon`, `nayuta-client` and every frontend.
//!
//! * [`types`] — `docs/PROTOCOL.md` §1–§2: logical keys, requests/responses, `UiUpdate`.
//! * [`keymap`] — user-customisable mode-switch bindings (shared by every frontend).
//! * [`frame`] — `u32 LE` length prefix + `postcard` payload (`MAX_FRAME_SIZE` = 4 MiB).
//! * [`endpoint`] — cross-platform default endpoint (`NAYUTA_SOCKET_PATH` override).
//!
//! The protocol is strictly synchronous: one [`Request`] produces exactly one [`Response`].

#![deny(missing_debug_implementations)]

pub mod config;
pub mod endpoint;
pub mod frame;
pub mod exclusion;
pub mod keymap;
pub mod types;

pub use config::{
    default_config_path, AutoEnglishConfig, NayutaConfig, CONFIG_PATH_ENV, DEFAULT_INTRA_THREADS,
    DEFAULT_LIVE_CONVERSION_MS, MAX_INTRA_THREADS, MAX_LIVE_CONVERSION_MS,
};
pub use endpoint::{
    default_endpoint, endpoint_from_env_or_default, endpoint_parent_dir, env_endpoint, to_name,
    SOCKET_ENV,
};
pub use frame::{read_frame, write_frame, FrameError};
pub use exclusion::{AppExclusions, MAX_EXCLUSIONS};
pub use keymap::{Action, Binding, Chord, Ctx, KeyName, Keymap, Resolution};
pub use types::{
    CandidateItem, CandidateList, EngineStatus, InputMode, KeyCode, KeyEvent, Modifiers,
    PreeditSpan, PreeditStyle, Request, Response, SessionId, UiUpdate, MAX_FRAME_SIZE,
    PROTOCOL_VERSION,
};

/// Application/release version (from `NAYUTA_VERSION` at build time, falling back to crate version).
pub const VERSION: &str = env!("NAYUTA_BUILD_VERSION");
