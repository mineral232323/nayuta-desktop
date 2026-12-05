//! # nayuta-session
//!
//! The daemon-side input state machine: romaji → hiragana ([`RomajiState`]), then the four input
//! states of `docs/PROTOCOL.md` §3.2 ([`Session`]).
//!
//! The frontend stays dumb: it sends logical keys and renders the returned
//! [`UiUpdate`](nayuta_proto::UiUpdate).

#![deny(missing_debug_implementations)]

mod romaji;
mod session;

pub use romaji::{is_romaji_char, RomajiState};
pub use session::{
    auto_english_from_env, live_delay_from_env, AutoEnglishMode, NullConverter, Segment, Session,
    SessionState, AUTO_ENGLISH_ENV, DEFAULT_LIVE_DELAY_MS, DEFAULT_PAGE_SIZE, LIVE_DELAY_ENV,
};

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
