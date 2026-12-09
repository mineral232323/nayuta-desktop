//! Protocol vocabulary shared by the daemon, the client and the frontends.
//!
//! The definitions mirror `docs/PROTOCOL.md` §2 exactly. Frontends normalise their platform key
//! codes to [`KeyCode`] + [`Modifiers`] before sending them, so the daemon never sees X11
//! KeySyms, Windows virtual keys or macOS key codes.

use serde::{Deserialize, Serialize};

use crate::config::NayutaConfig;

/// Version of the wire protocol. Sent in [`Request::Hello`].
pub const PROTOCOL_VERSION: u32 = 3;

/// Largest accepted `postcard` payload, in bytes. Larger frames are rejected and the connection
/// dropped.
pub const MAX_FRAME_SIZE: usize = 4 * 1024 * 1024;

/// Modifier state that accompanied a key press.
///
/// `#[serde(default)]` is what lets `config.toml` write a chord as `{ ctrl = true }` instead of
/// spelling out all four fields; the postcard wire format is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl Modifiers {
    /// No modifiers held.
    pub const fn none() -> Self {
        Modifiers {
            shift: false,
            ctrl: false,
            alt: false,
            super_key: false,
        }
    }

    /// Whether no modifier at all is held (neither command nor `Shift`).
    pub const fn is_none(&self) -> bool {
        !self.shift && !self.ctrl && !self.alt && !self.super_key
    }

    /// Whether a command modifier (Ctrl/Alt/Super) is held; such keys are passed through to the
    /// application instead of being consumed by the IME.
    pub const fn has_command(&self) -> bool {
        self.ctrl || self.alt || self.super_key
    }
}

/// OS-independent logical key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyCode {
    /// Printable character (ASCII lowercase/uppercase/digits/symbols, or full-width kana).
    Char(char),
    Space,
    Enter,
    Backspace,
    Delete,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    F6,
    F7,
    F8,
    F9,
    F10,
    Muhenkan,
    Henkan,
    HiraganaKatakana,
    Eisu,
}

/// One key press.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: Modifiers,
}

impl KeyEvent {
    /// A key press without modifiers.
    pub fn plain(code: KeyCode) -> Self {
        KeyEvent {
            code,
            modifiers: Modifiers::none(),
        }
    }

    /// A printable character key press without modifiers.
    pub fn ch(c: char) -> Self {
        KeyEvent::plain(KeyCode::Char(c))
    }
}

/// Identifier of a daemon-side session.
pub type SessionId = u64;

/// Whether a session composes Japanese or leaves the keys to the application.
///
/// The frontend owns the authoritative flag (on Windows that is the TSF
/// `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` compartment, which the OS also shows in its language
/// indicator); the daemon only needs to know whether to consume keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    /// Japanese input: keys become a preedit.
    #[default]
    Hiragana,
    /// Direct input: every key is passed through to the application.
    Alphanumeric,
}

impl InputMode {
    /// Whether keys are composed.
    pub fn is_composing(&self) -> bool {
        matches!(self, InputMode::Hiragana)
    }

    /// The mode a toggle key switches to.
    pub fn toggled(&self) -> Self {
        match self {
            InputMode::Hiragana => InputMode::Alphanumeric,
            InputMode::Alphanumeric => InputMode::Hiragana,
        }
    }
}

/// Requests sent by a frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Hello {
        protocol_version: u32,
        client_name: String,
    },
    Status,
    CreateSession,
    DestroySession {
        session_id: SessionId,
    },
    ProcessKey {
        session_id: SessionId,
        key: KeyEvent,
        /// Already-confirmed text before the cursor (the frontend may cut this to ~64 chars).
        surrounding_context: Option<String>,
        /// Already-confirmed text after the cursor (cut to ~32 chars); feeds the stage-2
        /// refiner's right context and is empty for secure input fields.
        #[serde(default)]
        surrounding_context_after: Option<String>,
    },
    /// Called by the frontend one-shot timer once the live-conversion delay elapsed.
    TriggerLiveConvert {
        session_id: SessionId,
        surrounding_context: Option<String>,
        #[serde(default)]
        surrounding_context_after: Option<String>,
    },
    /// Candidate picked by mouse click or direct selection.
    SelectCandidate {
        session_id: SessionId,
        index: usize,
        surrounding_context: Option<String>,
        #[serde(default)]
        surrounding_context_after: Option<String>,
    },
    FocusOut {
        session_id: SessionId,
    },
    Reset {
        session_id: SessionId,
    },
    UserDictAdd {
        reading: String,
        surface: String,
    },
    UserDictRemove {
        reading: String,
        surface: String,
    },
    UserDictList,
    UserDictExport,
    UserDictImport {
        tsv: String,
    },
    UserDictClear,
    /// Switches the session's mode (半角/全角, 英数/かな, Win+Space …).
    ///
    /// Frontends call this for every mode-key press instead of only painting a label: while a
    /// session is [`InputMode::Alphanumeric`] it passes every key straight through, so the mode a
    /// user sees is the mode the application actually gets.
    SetInputMode {
        session_id: SessionId,
        mode: InputMode,
    },
    Shutdown,
    GetConfig,
    SetConfig(NayutaConfig),
    ResetLearning,
    LearningExport,
    LearningImport {
        json: String,
    },
    EnglishWordsGet,
    EnglishWordsSet {
        content: String,
    },
}

/// Engine readiness, reported in every [`Response::Hello`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineStatus {
    /// Assets are still loading in the background.
    Loading,
    /// Fully operational (dictionary + bigram + ONNX rerankers).
    Ready,
    /// Operational without ONNX (dictionary + bigram only).
    Degraded,
    /// The engine could not be opened at all.
    Failed,
}

impl EngineStatus {
    /// Whether conversions can run with this status.
    pub fn is_usable(&self) -> bool {
        matches!(self, EngineStatus::Ready | EngineStatus::Degraded)
    }
}

/// Styling of one preedit span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreeditStyle {
    /// Plain unconfirmed text.
    Plain,
    /// Converted or currently typed text (usually underlined).
    Underline,
    /// The focused segment of a segment conversion (inverted/highlighted).
    Selected,
    /// A segment the stage-2 refiner flagged as a probable mis-conversion (`p_err >= 0.25`).
    Ambiguous,
}

/// One styled run of preedit text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreeditSpan {
    pub text: String,
    pub style: PreeditStyle,
}

/// One entry of the candidate window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateItem {
    pub surface: String,
    pub annotation: Option<String>,
}

/// Candidate window contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateList {
    pub items: Vec<CandidateItem>,
    pub cursor: usize,
    /// Candidates per page (9 by default).
    pub page_size: usize,
}

impl CandidateList {
    /// Candidate window for `surfaces` with `cursor` selected, 9 entries per page.
    pub fn new(surfaces: impl IntoIterator<Item = String>, cursor: usize) -> Self {
        let items: Vec<CandidateItem> = surfaces
            .into_iter()
            .map(|surface| CandidateItem {
                surface,
                annotation: None,
            })
            .collect();
        let cursor = if items.is_empty() {
            0
        } else {
            cursor.min(items.len() - 1)
        };
        CandidateList {
            items,
            cursor,
            page_size: 9,
        }
    }
}

/// The single thing the frontend has to render after every request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiUpdate {
    /// Consume the key: do not forward it to the application.
    pub handled: bool,
    /// Commit this text to the application.
    pub commit_text: Option<String>,
    /// Empty clears the preedit.
    pub preedit: Vec<PreeditSpan>,
    /// Optional character offset of the caret inside the flattened `preedit` (`None` = end of `Selected` span or end of preedit).
    pub preedit_cursor: Option<usize>,
    /// Auxiliary message (e.g. "engine loading").
    pub aux_text: Option<String>,
    /// `Some` shows the candidate window.
    pub candidates: Option<CandidateList>,
    /// `Some(ms)` arms the frontend's live-conversion timer, `None` disarms it.
    pub live_convert_after_ms: Option<u32>,
    /// `Some` reports that the session's mode changed (a mode key, or a toggle during input), so
    /// the frontend can repaint its own indicator from the value actually in effect.
    pub mode: Option<InputMode>,
}

impl UiUpdate {
    /// An update that forwards the key untouched.
    pub fn passthrough() -> Self {
        UiUpdate {
            handled: false,
            commit_text: None,
            preedit: Vec::new(),
            preedit_cursor: None,
            aux_text: None,
            candidates: None,
            live_convert_after_ms: None,
            mode: None,
        }
    }

    /// Builder: set `handled`.
    pub fn handled(mut self, handled: bool) -> Self {
        self.handled = handled;
        self
    }

    /// Builder: set the committed text.
    pub fn commit(mut self, text: impl Into<String>) -> Self {
        self.commit_text = Some(text.into());
        self
    }

    /// Builder: set the preedit.
    pub fn preedit(mut self, preedit: Vec<PreeditSpan>) -> Self {
        self.preedit = preedit;
        self
    }

    /// Builder: set the character caret position inside the flattened preedit.
    pub fn preedit_cursor(mut self, cursor: Option<usize>) -> Self {
        self.preedit_cursor = cursor;
        self
    }

    /// Builder: set the auxiliary message.
    pub fn aux(mut self, text: impl Into<String>) -> Self {
        self.aux_text = Some(text.into());
        self
    }

    /// Builder: set the candidate window.
    pub fn candidates(mut self, candidates: Option<CandidateList>) -> Self {
        self.candidates = candidates;
        self
    }

    /// Builder: arm (or disarm) the frontend live-conversion timer.
    pub fn live_after(mut self, ms: Option<u32>) -> Self {
        self.live_convert_after_ms = ms;
        self
    }

    /// Builder: report a mode change to the frontend.
    pub fn mode(mut self, mode: InputMode) -> Self {
        self.mode = Some(mode);
        self
    }
}

/// Replies to [`Request`]; exactly one per request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Hello {
        protocol_version: u32,
        engine_status: EngineStatus,
        daemon_pid: u32,
    },
    Status {
        engine_status: EngineStatus,
        has_scorer: bool,
        has_refiner: bool,
        online_updates: u64,
        user_dict_entries: usize,
    },
    SessionCreated {
        session_id: SessionId,
    },
    Ui(UiUpdate),
    UserDictEntries(Vec<(String, String)>),
    UserDictTsv(String),
    ImportedCount(usize),
    LearningJson(String),
    LearningUpdates(u64),
    Ok,
    Error {
        message: String,
    },
    Config(NayutaConfig),
    EnglishWords(String),
}
