//! Input session state machine: romaji → kana → live conversion → segment conversion.
//!
//! Implements `docs/PROTOCOL.md` §3.2. Every method returns a
//! [`UiUpdate`] so a frontend never needs to know about the internal state; it only renders what
//! it is given and arms its own timer when `live_convert_after_ms` is set.

use std::fmt;

use nayuta_engine::{initial_segment_index, next_segment_index, Converter, BERT_MAX_CANDIDATES};
use nayuta_proto::{
    AutoEnglishConfig, CandidateList, EngineStatus, InputMode, KeyCode, KeyEvent, NayutaConfig,
    PreeditSpan, PreeditStyle, UiUpdate,
};

use crate::romaji::{is_romaji_char, RomajiState};

/// Live-conversion delay when neither the caller nor `NAYUTA_LIVE_CONVERSION_MS` sets one.
pub const DEFAULT_LIVE_DELAY_MS: u32 = 500;

/// Candidates per candidate-window page.
pub const DEFAULT_PAGE_SIZE: usize = 9;

/// Environment variable overriding [`DEFAULT_LIVE_DELAY_MS`].
pub const LIVE_DELAY_ENV: &str = "NAYUTA_LIVE_CONVERSION_MS";

/// Environment variable overriding [`AutoEnglishMode`] (`auto` | `candidates` | `off`).
pub const AUTO_ENGLISH_ENV: &str = "NAYUTA_AUTO_ENGLISH";

/// How lowercase ASCII typing interacts with the English word list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutoEnglishMode {
    /// Switch the preedit directly into `LatinComposing` as soon as the typed sequence breaks
    /// Japanese romaji and matches a known English word or prefix (default).
    #[default]
    Auto,
    /// Keep the Japanese preedit, but surface matching English words in conversion candidates.
    Candidates,
    /// Disable lowercase auto-English detection (`Shift + letter` still triggers `LatinComposing`).
    Off,
}

impl AutoEnglishMode {
    /// Parses `auto`, `candidates`, or `off` (case-insensitive).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "switch" | "on" | "1" | "true" => Some(AutoEnglishMode::Auto),
            "candidates" | "candidate" => Some(AutoEnglishMode::Candidates),
            "off" | "0" | "false" | "none" => Some(AutoEnglishMode::Off),
            _ => None,
        }
    }
}

impl From<AutoEnglishConfig> for AutoEnglishMode {
    fn from(value: AutoEnglishConfig) -> Self {
        match value {
            AutoEnglishConfig::Auto => AutoEnglishMode::Auto,
            AutoEnglishConfig::Candidates => AutoEnglishMode::Candidates,
            AutoEnglishConfig::Off => AutoEnglishMode::Off,
        }
    }
}

impl From<AutoEnglishMode> for AutoEnglishConfig {
    fn from(value: AutoEnglishMode) -> Self {
        match value {
            AutoEnglishMode::Auto => AutoEnglishConfig::Auto,
            AutoEnglishMode::Candidates => AutoEnglishConfig::Candidates,
            AutoEnglishMode::Off => AutoEnglishConfig::Off,
        }
    }
}

/// Reads `NAYUTA_AUTO_ENGLISH`, defaulting to [`AutoEnglishMode::Auto`].
pub fn auto_english_from_env() -> AutoEnglishMode {
    std::env::var(AUTO_ENGLISH_ENV)
        .ok()
        .and_then(|value| AutoEnglishMode::parse(&value))
        .unwrap_or_default()
}

/// Which of the input states the session is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Nothing typed.
    Idle,
    /// Reading (hiragana) is being typed.
    Composing,
    /// Temporary Latin/English mode triggered by Shift+letter; returns to Japanese on commit.
    LatinComposing,
    /// Live conversion result shown, no candidate window.
    LiveConverted,
    /// Per-segment conversion with a candidate window.
    SegmentConverting,
}

/// One word of the converted sentence.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// Start index in the reading (characters).
    pub start: usize,
    /// End index in the reading (characters, exclusive).
    pub end: usize,
    /// Candidate surfaces; index 0 is the adopted surface.
    pub candidates: Vec<String>,
    /// Whether the engine flagged this segment as a probable mis-conversion.
    pub ambiguous: bool,
    /// Ambiguity score from the engine (larger means less certain; `-inf` when certain).
    pub ambiguity_score: f32,
}

impl Segment {
    /// Surface at `selected`, falling back to the first candidate.
    fn surface(&self, selected: usize) -> &str {
        self.candidates
            .get(selected)
            .or_else(|| self.candidates.first())
            .map(String::as_str)
            .unwrap_or("")
    }

    fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// A converter that never finds anything, used while the daemon is still loading assets.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullConverter;

impl Converter for NullConverter {
    fn convert(&self, _reading: &str, _context: &str) -> Vec<String> {
        Vec::new()
    }

    fn segments(&self, _reading: &str, _context: &str) -> Vec<nayuta_engine::Segment> {
        Vec::new()
    }

    fn candidates_for(&self, _reading: &str) -> Vec<String> {
        Vec::new()
    }

    fn learn(&self, _context: &str, _reading: &str, _candidates: &[String], _chosen: usize) {}
}

/// One input context (an application's text field) on the daemon side.
pub struct Session {
    romaji: RomajiState,
    reading: String,
    /// Raw ASCII romaji keystrokes typed for the current Japanese composition (cleared on
    /// non-ASCII input or mid-reading deletion so auto-English never fires on stale text).
    raw_romaji: String,
    state: SessionState,
    segments: Vec<Segment>,
    selected: Vec<usize>,
    focused: usize,
    live_delay_ms: u32,
    shift_latin: bool,
    auto_english: AutoEnglishMode,
    auto_return_to_japanese: bool,
    online_learning: bool,
    ambiguous_focus: bool,
    live_ambiguous_candidates: bool,
    /// Whether the current `LatinComposing` session was entered automatically (from lowercase
    /// `AutoEnglishMode::Auto`) rather than explicitly via `Shift + letter`.
    auto_latin: bool,
    /// Whether this session consumes keys ([`InputMode::Hiragana`]) or passes them all through.
    mode: InputMode,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("state", &self.state)
            .field("reading", &self.reading)
            .field("raw_romaji", &self.raw_romaji)
            .field("pending", &self.romaji.pending())
            .field("segments", &self.segments.len())
            .field("focused", &self.focused)
            .field("live_delay_ms", &self.live_delay_ms)
            .field("shift_latin", &self.shift_latin)
            .field("auto_english", &self.auto_english)
            .field("auto_return_to_japanese", &self.auto_return_to_japanese)
            .field("online_learning", &self.online_learning)
            .field("ambiguous_focus", &self.ambiguous_focus)
            .field("live_ambiguous_candidates", &self.live_ambiguous_candidates)
            .field("auto_latin", &self.auto_latin)
            .field("mode", &self.mode)
            .finish()
    }
}

impl Default for Session {
    fn default() -> Self {
        Session::new()
    }
}

fn context(context: Option<&str>) -> &str {
    context.unwrap_or("")
}

fn span_string(chars: &[char], start: usize, end: usize) -> String {
    chars
        .get(start.min(chars.len())..end.min(chars.len()))
        .map(|slice| slice.iter().collect())
        .unwrap_or_default()
}

fn hiragana_to_katakana(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{3041}'..='\u{3096}' => {
                char::from_u32(c as u32 + 0x60).unwrap_or(c)
            }
            _ => c,
        })
        .collect()
}

fn ascii_to_fullwidth(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
            ' ' => '\u{3000}',
            _ => c,
        })
        .collect()
}

impl Session {
    /// A session using `NAYUTA_LIVE_CONVERSION_MS` and `NAYUTA_AUTO_ENGLISH`.
    pub fn new() -> Self {
        Session::with_options(live_delay_from_env(), auto_english_from_env())
    }

    /// A session with an explicit live-conversion delay (`0` disables the timer) and the default
    /// auto-English mode.
    pub fn with_live_delay_ms(live_delay_ms: u32) -> Self {
        Session::with_options(live_delay_ms, AutoEnglishMode::default())
    }

    /// A session with explicit live-conversion delay and auto-English mode.
    pub fn with_options(live_delay_ms: u32, auto_english: AutoEnglishMode) -> Self {
        Session {
            romaji: RomajiState::new(),
            reading: String::new(),
            raw_romaji: String::new(),
            state: SessionState::Idle,
            segments: Vec::new(),
            selected: Vec::new(),
            focused: 0,
            live_delay_ms,
            shift_latin: true,
            auto_english,
            auto_return_to_japanese: true,
            online_learning: true,
            ambiguous_focus: true,
            live_ambiguous_candidates: false,
            auto_latin: false,
            mode: InputMode::Hiragana,
        }
    }

    /// A session initialized from [`NayutaConfig`].
    pub fn from_config(config: &NayutaConfig) -> Self {
        let mut session = Session::with_options(
            config.effective_live_delay_ms(),
            config.auto_english.into(),
        );
        session.apply_config(config);
        session
    }

    /// Applies updated user configuration without clearing in-progress input.
    pub fn apply_config(&mut self, config: &NayutaConfig) {
        self.live_delay_ms = config.effective_live_delay_ms();
        self.shift_latin = config.shift_latin;
        self.auto_english = config.auto_english.into();
        self.auto_return_to_japanese = config.auto_return_to_japanese;
        self.online_learning = config.online_learning;
        self.ambiguous_focus = config.ambiguous_focus;
        self.live_ambiguous_candidates = config.live_ambiguous_candidates;
    }

    /// Configured live-conversion delay in milliseconds.
    pub fn live_delay_ms(&self) -> u32 {
        self.live_delay_ms
    }

    /// Updates the live-conversion delay (`0` disables the timer).
    pub fn set_live_delay_ms(&mut self, live_delay_ms: u32) {
        self.live_delay_ms = live_delay_ms;
    }

    /// Configured auto-English mode.
    pub fn auto_english_mode(&self) -> AutoEnglishMode {
        self.auto_english
    }

    /// Updates the auto-English mode.
    pub fn set_auto_english_mode(&mut self, mode: AutoEnglishMode) {
        self.auto_english = mode;
    }

    /// Whether entering conversion focuses the first ambiguous segment automatically.
    pub fn ambiguous_focus(&self) -> bool {
        self.ambiguous_focus
    }

    /// Updates automatic focus on ambiguous segments when entering conversion.
    pub fn set_ambiguous_focus(&mut self, enabled: bool) {
        self.ambiguous_focus = enabled;
    }

    /// Whether live conversion opens candidates automatically when an ambiguous segment exists.
    pub fn live_ambiguous_candidates(&self) -> bool {
        self.live_ambiguous_candidates
    }

    /// Updates automatic candidate display for ambiguous segments after live conversion.
    pub fn set_live_ambiguous_candidates(&mut self, enabled: bool) {
        self.live_ambiguous_candidates = enabled;
    }

    /// Current state.
    pub fn state(&self) -> SessionState {
        self.state
    }

    /// Confirmed reading (hiragana) for the current input.
    pub fn reading(&self) -> &str {
        &self.reading
    }

    /// Pending (unconverted) romaji.
    pub fn pending_romaji(&self) -> &str {
        self.romaji.pending()
    }

    /// Converted segments of the current sentence.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Index of the focused segment.
    pub fn focused_segment(&self) -> usize {
        self.focused
    }

    /// Selected candidate index of `segment`.
    pub fn selected_candidate(&self, segment: usize) -> usize {
        self.selected.get(segment).copied().unwrap_or(0)
    }

    // ---------------------------------------------------------------- keys

    /// Handles one key press.
    pub fn process_key(
        &mut self,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
        engine_status: EngineStatus,
    ) -> UiUpdate {
        // 英字/直接入力 mode: nothing is composed, so every key belongs to the application.
        if self.mode == InputMode::Alphanumeric {
            return UiUpdate::passthrough();
        }
        match self.state {
            SessionState::Idle => self.key_idle(key),
            SessionState::Composing => {
                self.key_composing(key, surrounding_context, converter, engine_status)
            }
            SessionState::LatinComposing => self.key_latin(key, converter),
            SessionState::LiveConverted => {
                self.key_live(key, surrounding_context, converter, engine_status)
            }
            SessionState::SegmentConverting => {
                self.key_segment(key, surrounding_context, converter)
            }
        }
    }

    /// Called by the frontend when its live-conversion timer expires.
    pub fn trigger_live_convert(
        &mut self,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
        engine_status: EngineStatus,
    ) -> UiUpdate {
        if self.state != SessionState::Composing {
            return self.current_ui(false);
        }
        if self.reading.is_empty() {
            return self.empty_ui(false);
        }
        if !engine_status.is_usable() {
            return self
                .composing_ui(true)
                .aux("エンジン読み込み中…")
                .live_after(None);
        }
        if !self.romaji.is_ready_to_live_convert() {
            // Incomplete romaji (including a single bare "n"): wait for the next character.
            return self.composing_ui(true).live_after(None);
        }

        self.absorb_pending_romaji();
        let engine_segments = converter.segments(&self.reading, context(surrounding_context));
        if engine_segments.is_empty() {
            return self.composing_ui(true).live_after(None);
        }
        self.adopt_segments(engine_segments, converter);
        self.inject_english_candidates(converter);
        let converted: String = self
            .segments
            .iter()
            .filter_map(|segment| segment.candidates.first())
            .cloned()
            .collect();
        if converted == self.reading {
            self.segments.clear();
            self.selected.clear();
            self.focused = 0;
            // Nothing to show yet: stay in Composing without re-arming the timer.
            return self.composing_ui(true).live_after(None);
        }

        if self.live_ambiguous_candidates && self.has_ambiguous_segment() {
            self.focus_initial_segment(true);
        }
        self.state = SessionState::LiveConverted;
        self.current_ui(true)
    }

    /// Candidate picked directly (mouse click, or a frontend that renders its own list).
    pub fn select_candidate(
        &mut self,
        index: usize,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
    ) -> UiUpdate {
        match self.state {
            SessionState::Idle | SessionState::LatinComposing => self.current_ui(false),
            SessionState::SegmentConverting => {
                self.pick_candidate_index(index, surrounding_context, converter)
            }
            SessionState::LiveConverted if self.has_live_candidates() => {
                self.state = SessionState::SegmentConverting;
                self.pick_candidate_index(index, surrounding_context, converter)
            }
            SessionState::LiveConverted | SessionState::Composing => {
                if self.reading.is_empty() {
                    return self.current_ui(false);
                }
                self.absorb_pending_romaji();
                let text = self.reading.clone();
                let candidates = converter.convert(&text, context(surrounding_context));
                let Some(chosen) = candidates.get(index).cloned() else {
                    return self.current_ui(true);
                };
                self.learn_sentence(context(surrounding_context), &text, &candidates, index, converter);
                self.reset_state();
                self.commit_ui(chosen, true)
            }
        }
    }

    /// Application lost focus: drop the pending input without committing anything.
    pub fn focus_out(&mut self) -> UiUpdate {
        let handled = self.state != SessionState::Idle;
        self.reset_state();
        self.empty_ui(handled)
    }

    /// Explicit reset (`Request::Reset`).
    pub fn reset(&mut self) -> UiUpdate {
        let handled = self.state != SessionState::Idle;
        self.reset_state();
        self.empty_ui(handled)
    }

    /// Current [`InputMode`].
    pub fn input_mode(&self) -> InputMode {
        self.mode
    }

    /// Switches to `mode` (`Request::SetInputMode`).
    ///
    /// A mode key pressed mid-composition commits what is already typed instead of dropping it
    /// (matching MS-IME: 変換中に半角/全角を押すと確定してから切り替わる), then the session is
    /// cleared. In [`InputMode::Alphanumeric`] every later key is passed through untouched, which
    /// is what makes 英数 / 半角全角 actually stop Japanese input rather than only relabel it.
    pub fn set_input_mode(&mut self, mode: InputMode) -> UiUpdate {
        if mode == self.mode {
            return self.current_ui(false);
        }
        // `commit_reading_as_hiragana` resets the state machine, so clearing here would drop the
        // pending romaji a second time (and, in `LatinComposing`, the typed latin text).
        let update = if self.state == SessionState::Idle {
            self.empty_ui(true)
        } else {
            self.commit_reading_as_hiragana()
        };
        self.mode = mode;
        update.mode(mode).handled(true)
    }

    /// Toggles between [`InputMode::Hiragana`] and [`InputMode::Alphanumeric`].
    pub fn toggle_input_mode(&mut self) -> UiUpdate {
        self.set_input_mode(self.mode.toggled())
    }

    // ------------------------------------------------------------- handlers

    fn key_idle(&mut self, key: &KeyEvent) -> UiUpdate {
        if key.modifiers.has_command() {
            return UiUpdate::passthrough();
        }
        match &key.code {
            KeyCode::Char(c) if self.shift_latin && is_latin_trigger(*c, key.modifiers.shift) => {
                self.enter_latin(latin_char(*c, key.modifiers.shift), None)
            }
            KeyCode::Char(c) if is_typing_char(*c, key) => {
                self.state = SessionState::Composing;
                self.reading.clear();
                self.begin_typing(*c);
                self.composing_ui(true)
            }
            _ => UiUpdate::passthrough(),
        }
    }

    fn key_latin(&mut self, key: &KeyEvent, converter: &dyn Converter) -> UiUpdate {
        if key.modifiers.has_command() {
            return self.latin_ui(false);
        }
        match &key.code {
            KeyCode::Char(c) if is_latin_char(*c) => {
                let ch = latin_char(*c, key.modifiers.shift);
                if key.modifiers.shift && ch.is_ascii_uppercase() {
                    self.auto_latin = false;
                }
                self.reading.push(ch);
                if let Some(update) = self.maybe_return_to_japanese_from_latin(converter) {
                    return update;
                }
                self.latin_ui(true)
            }
            KeyCode::Backspace => {
                self.reading.pop();
                if self.reading.is_empty() {
                    self.reset_state();
                    return self.empty_ui(true);
                }
                self.latin_ui(true)
            }
            KeyCode::Escape => {
                self.reset_state();
                self.empty_ui(true)
            }
            KeyCode::Enter | KeyCode::F10 => {
                let text = std::mem::take(&mut self.reading);
                self.reset_state();
                if text.is_empty() {
                    return self.empty_ui(false);
                }
                self.commit_ui(text, true)
            }
            KeyCode::Space => {
                let mut text = std::mem::take(&mut self.reading);
                self.reset_state();
                text.push(' ');
                self.commit_ui(text, true)
            }
            KeyCode::F9 => {
                let text = ascii_to_fullwidth(&std::mem::take(&mut self.reading));
                self.reset_state();
                if text.is_empty() {
                    return self.empty_ui(false);
                }
                self.commit_ui(text, true)
            }
            _ => self.latin_ui(false),
        }
    }

    fn enter_latin(&mut self, first: char, committed_prefix: Option<String>) -> UiUpdate {
        self.reset_state();
        self.state = SessionState::LatinComposing;
        self.reading.push(first);
        let mut update = self.latin_ui(true);
        if let Some(prefix) = committed_prefix.filter(|s| !s.is_empty()) {
            update.commit_text = Some(prefix);
        }
        update
    }

    fn key_composing(
        &mut self,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
        engine_status: EngineStatus,
    ) -> UiUpdate {
        if key.modifiers.has_command() {
            return self.composing_ui(false);
        }
        match &key.code {
            KeyCode::Char(c) if self.shift_latin && is_latin_trigger(*c, key.modifiers.shift) => {
                self.absorb_pending_romaji();
                let prev = std::mem::take(&mut self.reading);
                self.enter_latin(latin_char(*c, key.modifiers.shift), Some(prev))
            }
            KeyCode::Char(c) if is_typing_char(*c, key) => {
                self.begin_typing(*c);
                if let Some(update) = self.maybe_auto_switch_latin(converter) {
                    return update;
                }
                self.composing_ui(true)
            }
            KeyCode::Char(c) if c.is_ascii_graphic() => {
                // Commit the pending Japanese reading followed by the literal ASCII char (e.g.
                // digits or symbols) so text order never scrambles.
                self.absorb_pending_romaji();
                let mut text = std::mem::take(&mut self.reading);
                text.push(*c);
                self.reset_state();
                self.commit_ui(text, true)
            }
            KeyCode::Backspace => {
                let pending_len = self.romaji.pending().len();
                if self.romaji.backspace() {
                    let removed = pending_len.saturating_sub(self.romaji.pending().len());
                    for _ in 0..removed {
                        self.raw_romaji.pop();
                    }
                    self.romaji.reabsorb_suffix(&mut self.reading);
                    if self.reading.is_empty() && self.romaji.is_empty() {
                        self.reset_state();
                        return self.empty_ui(true);
                    }
                    return self.composing_ui(true);
                }
                if self.reading.pop().is_some() {
                    // Once an already-converted kana is deleted, stop tracking raw romaji for this
                    // composition so auto-English never mismatches the edited text.
                    self.raw_romaji.clear();
                    self.romaji.reabsorb_suffix(&mut self.reading);
                    if self.reading.is_empty() && self.romaji.is_empty() {
                        self.reset_state();
                        return self.empty_ui(true);
                    }
                    return self.composing_ui(true);
                }
                UiUpdate::passthrough()
            }
            KeyCode::Escape => {
                self.reset_state();
                self.empty_ui(true)
            }
            KeyCode::Enter if key.modifiers.shift => self.commit_reading_as_hiragana(),
            KeyCode::Enter => {
                self.absorb_pending_romaji();
                let text = std::mem::take(&mut self.reading);
                if text.is_empty() {
                    self.reset_state();
                    return self.empty_ui(false);
                }
                self.reset_state();
                self.commit_ui(text, true)
            }
            KeyCode::Muhenkan => self.composing_ui(true).live_after(None),
            KeyCode::F6 => self.commit_reading_as_hiragana(),
            KeyCode::F7 => self.commit_reading_as_katakana(),
            KeyCode::F9 => self.commit_raw_ascii(true),
            KeyCode::F10 => self.commit_raw_ascii(false),
            KeyCode::Space | KeyCode::Henkan => {
                if !self.romaji.is_ready_to_convert() {
                    // Pending consonant (e.g. "git", "linux", "vim"): if the raw ASCII matches a
                    // known English word, promote it into English conversion instead of stalling.
                    if let Some(update) = self.try_english_segment_on_space(converter) {
                        return update;
                    }
                    // Otherwise an incomplete syllable ("k", "ky") cannot be converted yet; keeping
                    // it in Composing avoids stranding it in the romaji buffer during segment mode.
                    return self.composing_ui(true).live_after(None);
                }
                self.start_segment_conversion(surrounding_context, converter, engine_status)
            }
            _ => self.composing_ui(false),
        }
    }

    fn key_live(
        &mut self,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
        _engine_status: EngineStatus,
    ) -> UiUpdate {
        if key.modifiers.has_command() {
            return self.current_ui(false);
        }
        let has_live_candidates = self.has_live_candidates();
        let shift = key.modifiers.shift;
        match &key.code {
            KeyCode::Char(c) if self.shift_latin && is_latin_trigger(*c, shift) => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.enter_latin(latin_char(*c, shift), Some(text))
            }
            KeyCode::Char(c)
                if has_live_candidates && c.is_ascii_digit() && !shift && *c != '0' =>
            {
                self.state = SessionState::SegmentConverting;
                self.key_segment(key, surrounding_context, converter)
            }
            KeyCode::Char(c) if is_typing_char(*c, key) => {
                // Typing through a live conversion returns to Composing without committing.
                self.state = SessionState::Composing;
                self.segments.clear();
                self.selected.clear();
                self.focused = 0;
                self.begin_typing(*c);
                self.composing_ui(true)
            }
            KeyCode::Char(c) if c.is_ascii_graphic() => {
                let mut text = self.commit_segments(context(surrounding_context), converter);
                text.push(*c);
                self.commit_ui(text, true)
            }
            KeyCode::Enter if shift => self.commit_reading_as_hiragana(),
            KeyCode::Enter => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.commit_ui(text, true)
            }
            KeyCode::Space
            | KeyCode::Down
            | KeyCode::PageDown
            | KeyCode::Up
            | KeyCode::PageUp
            | KeyCode::Right
            | KeyCode::Left
            | KeyCode::Tab
                if has_live_candidates =>
            {
                self.state = SessionState::SegmentConverting;
                self.key_segment(key, surrounding_context, converter)
            }
            KeyCode::Space | KeyCode::Down => {
                self.state = SessionState::SegmentConverting;
                self.focus_initial_segment(self.ambiguous_focus);
                self.current_ui(true)
            }
            KeyCode::Tab => {
                self.state = SessionState::SegmentConverting;
                self.focus_initial_segment(true);
                self.current_ui(true)
            }
            KeyCode::Escape | KeyCode::Backspace | KeyCode::Muhenkan => {
                self.state = SessionState::Composing;
                self.segments.clear();
                self.selected.clear();
                self.focused = 0;
                // Do not re-arm live conversion after an explicit cancel so the user can commit
                // the hiragana reading with Enter without fighting the timer.
                self.composing_ui(true).live_after(None)
            }
            KeyCode::F6 => self.commit_reading_as_hiragana(),
            KeyCode::F7 => self.commit_reading_as_katakana(),
            KeyCode::F9 => self.commit_raw_ascii(true),
            KeyCode::F10 => self.commit_raw_ascii(false),
            _ => self.current_ui(false),
        }
    }

    fn key_segment(
        &mut self,
        key: &KeyEvent,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
    ) -> UiUpdate {
        let shift = key.modifiers.shift;
        if key.modifiers.has_command() {
            return self.current_ui(false);
        }
        match &key.code {
            KeyCode::Char(c) if c.is_ascii_digit() && !shift && *c != '0' => {
                let index = (*c as u8 - b'1') as usize;
                self.pick_candidate_index(index, surrounding_context, converter)
            }
            KeyCode::Char(c) if self.shift_latin && is_latin_trigger(*c, shift) => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.enter_latin(latin_char(*c, shift), Some(text))
            }
            KeyCode::Char(c) if is_typing_char_for_typing(*c, shift) => {
                // Commit (and learn) the current sentence, then start a fresh composing buffer.
                let text = self.commit_segments(context(surrounding_context), converter);
                self.state = SessionState::Composing;
                self.begin_typing(*c);
                let mut update = self.composing_ui(true);
                update.commit_text = Some(text);
                update
            }
            KeyCode::Char(c) if c.is_ascii_graphic() => {
                let mut text = self.commit_segments(context(surrounding_context), converter);
                text.push(*c);
                self.commit_ui(text, true)
            }
            KeyCode::Space if shift => {
                // Shift + Space walks back through the candidates like Up / PageUp.
                self.cycle_candidate(false);
                self.segment_ui(true)
            }
            KeyCode::Space | KeyCode::Down | KeyCode::PageDown => {
                self.cycle_candidate(true);
                self.segment_ui(true)
            }
            KeyCode::Up | KeyCode::PageUp => {
                self.cycle_candidate(false);
                self.segment_ui(true)
            }
            KeyCode::Right if shift => {
                self.extend_segment(converter);
                self.segment_ui(true)
            }
            KeyCode::Left if shift => {
                self.shrink_segment(converter);
                self.segment_ui(true)
            }
            KeyCode::Right => {
                if self.focused + 1 < self.segments.len() {
                    self.focused += 1;
                }
                self.segment_ui(true)
            }
            KeyCode::Left => {
                self.focused = self.focused.saturating_sub(1);
                self.segment_ui(true)
            }
            KeyCode::Tab if shift => {
                self.jump_ambiguous(false);
                self.segment_ui(true)
            }
            KeyCode::Tab => {
                self.jump_ambiguous(true);
                self.segment_ui(true)
            }
            KeyCode::Enter if shift => self.commit_reading_as_hiragana(),
            KeyCode::Enter => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.commit_ui(text, true)
            }
            KeyCode::Escape | KeyCode::Backspace | KeyCode::Muhenkan => {
                self.state = SessionState::Composing;
                self.segments.clear();
                self.selected.clear();
                self.focused = 0;
                self.composing_ui(true).live_after(None)
            }
            KeyCode::F6 => self.commit_reading_as_hiragana(),
            KeyCode::F7 => self.commit_reading_as_katakana(),
            KeyCode::F9 => self.commit_raw_ascii(true),
            KeyCode::F10 => self.commit_raw_ascii(false),
            _ => self.segment_ui(false),
        }
    }

    // ------------------------------------------------------------- helpers

    /// Appends one typed character (romaji or full-width kana) to the reading.
    fn begin_typing(&mut self, c: char) {
        if is_romaji_char(c) {
            if c.is_ascii_alphabetic() {
                // Only keep raw_romaji clean when we started from empty or already tracking ASCII.
                if self.reading.is_empty() && self.romaji.is_empty() || !self.raw_romaji.is_empty() {
                    self.raw_romaji.push(c);
                }
            } else {
                self.raw_romaji.clear();
            }
            let kana = self.romaji.input(c);
            self.reading.push_str(&kana);
        } else {
            self.raw_romaji.clear();
            self.reading.push(c);
        }
    }

    /// Returns from auto-entered `LatinComposing` to Japanese `Composing` when the user seamlessly
    /// continues typing Japanese after an English word (e.g. `rustnobenkyouhou` → commit `rust`,
    /// compose `のべんきょうほう`; `gitno...` → commit `git`, compose `の...`).
    ///
    /// Explicit `Shift + letter` Latin sessions (`auto_latin == false`) never auto-split, so
    /// arbitrary proper nouns and identifiers (e.g. `Pokemon`, `Warhammer`, `Ratatui`) stay intact.
    ///
    /// Additional guards against false splits:
    /// - valid English continuations (`rustup`, `dockerfile`, `github`) via `has_english_prefix`
    /// - English inflections (`rusted`, `rusting`, `rusty`, `tests`) because those suffixes do not
    ///   form pure hiragana
    /// - identifiers / paths / numbers / CamelCase (`rust_no`, `nayuta-desktop`, `rustHub`)
    fn maybe_return_to_japanese_from_latin(
        &mut self,
        converter: &dyn Converter,
    ) -> Option<UiUpdate> {
        if !self.auto_latin
            || !self.auto_return_to_japanese
            || self.auto_english == AutoEnglishMode::Off
        {
            return None;
        }
        // Only plain alphabetic words split back into Japanese; symbols or digits indicate
        // code, paths, identifiers, or URLs.
        if self.reading.len() < 5 || !self.reading.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        if converter.has_english_prefix(&self.reading) {
            return None;
        }

        // Look for the longest known English word prefix (>= 3 chars) followed by a lowercase
        // suffix (>= 2 chars) that converts cleanly to pure hiragana with no pending buffer.
        let total = self.reading.len();
        for split in (3..=total - 2).rev() {
            let (prefix, suffix) = self.reading.split_at(split);
            if !suffix.bytes().all(|b| b.is_ascii_lowercase()) {
                continue;
            }
            if converter.english_word(prefix).is_none() {
                continue;
            }
            if let Some(kana) = pure_hiragana_from_romaji(suffix) {
                let committed = prefix.to_string();
                let raw = suffix.to_string();
                self.reset_state();
                self.state = SessionState::Composing;
                self.reading = kana;
                self.raw_romaji = raw;
                let mut update = self.composing_ui(true);
                update.commit_text = Some(committed);
                return Some(update);
            }
        }
        None
    }

    /// Switches to `LatinComposing` immediately when `AutoEnglishMode::Auto` is active, the typed
    /// ASCII sequence has at least 3 letters, Japanese romaji conversion has already broken (an
    /// ASCII letter leaked into `reading`), and either:
    /// - the word list recognizes the current sequence as an English prefix (`cmake`, `rust`), or
    /// - the preceding sequence (`len - 1 >= 3`) is an exact English word whose trailing consonant
    ///   just leaked when the user started typing Japanese after it (`gitn` → `gitno`, `linuxn` →
    ///   `linuxno`).
    fn maybe_auto_switch_latin(&mut self, converter: &dyn Converter) -> Option<UiUpdate> {
        if self.auto_english != AutoEnglishMode::Auto {
            return None;
        }
        if self.raw_romaji.len() < 3
            || !self.raw_romaji.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return None;
        }
        if !has_romaji_break(&self.reading) {
            return None;
        }
        let matches_prefix = converter.has_english_prefix(&self.raw_romaji);
        let matches_preceding_word = self.raw_romaji.len() >= 4
            && converter
                .english_word(&self.raw_romaji[..self.raw_romaji.len() - 1])
                .is_some();
        if !matches_prefix && !matches_preceding_word {
            return None;
        }
        let latin = std::mem::take(&mut self.raw_romaji);
        self.reset_state();
        self.state = SessionState::LatinComposing;
        self.auto_latin = true;
        self.reading = latin;
        Some(self.latin_ui(true))
    }

    /// Promotes a pending-consonant English word (e.g. `git`, `linux`, `vim`) on `Space`.
    fn try_english_segment_on_space(&mut self, converter: &dyn Converter) -> Option<UiUpdate> {
        if self.auto_english == AutoEnglishMode::Off || self.raw_romaji.len() < 3 {
            return None;
        }
        let canonical = converter.english_word(&self.raw_romaji)?;
        let raw = self.raw_romaji.clone();
        self.absorb_pending_romaji();
        let fallback = self.reading.clone();
        let mut candidates = Vec::new();
        candidates.push(raw.clone());
        if canonical != raw {
            candidates.push(canonical);
        }
        if !fallback.is_empty() && !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
        let len = self.reading.chars().count().max(1);
        self.segments = vec![Segment {
            start: 0,
            end: len,
            candidates,
            ambiguous: false,
            ambiguity_score: f32::NEG_INFINITY,
        }];
        self.selected = vec![0];
        self.focused = 0;
        self.state = SessionState::SegmentConverting;
        Some(self.current_ui(true))
    }

    /// Injects matching English candidates when `AutoEnglishMode != Off`.
    fn inject_english_candidates(&mut self, converter: &dyn Converter) {
        if self.auto_english == AutoEnglishMode::Off || self.raw_romaji.len() < 3 {
            return;
        }
        let Some(canonical) = converter.english_word(&self.raw_romaji) else {
            return;
        };
        let romaji_broken = has_romaji_break(&self.reading);
        // For pure-hiragana words (e.g. `made`, `home`, `code`), require >= 4 chars so short
        // particles/words (`no`, `to`, `are`) stay undisturbed, and place English after the top
        // Japanese candidate. When romaji broke (e.g. `Candidates` mode on `cmake`/`rust`), put
        // English first.
        if !romaji_broken && self.raw_romaji.len() < 4 {
            return;
        }
        let mut english_forms = Vec::new();
        english_forms.push(self.raw_romaji.clone());
        if canonical != self.raw_romaji {
            english_forms.push(canonical);
        }
        if romaji_broken {
            let len = self.reading.chars().count().max(1);
            let mut candidates = english_forms;
            for seg_cand in self
                .segments
                .first()
                .map(|s| s.candidates.as_slice())
                .unwrap_or(&[])
            {
                if !candidates.contains(seg_cand) {
                    candidates.push(seg_cand.clone());
                }
            }
            self.segments = vec![Segment {
                start: 0,
                end: len,
                candidates,
                ambiguous: false,
                ambiguity_score: f32::NEG_INFINITY,
            }];
            self.selected = vec![0];
            self.focused = 0;
        } else if self.segments.len() == 1 {
            let cands = &mut self.segments[0].candidates;
            let insert_at = cands.len().min(1);
            let mut offset = 0;
            for form in english_forms {
                if !cands.contains(&form) {
                    cands.insert(insert_at + offset, form);
                    offset += 1;
                }
            }
        }
    }

    fn commit_raw_ascii(&mut self, fullwidth: bool) -> UiUpdate {
        let base = if !self.raw_romaji.is_empty() {
            std::mem::take(&mut self.raw_romaji)
        } else {
            self.absorb_pending_romaji();
            std::mem::take(&mut self.reading)
        };
        self.reset_state();
        if base.is_empty() {
            return self.empty_ui(false);
        }
        let text = if fullwidth {
            ascii_to_fullwidth(&base)
        } else {
            base
        };
        self.commit_ui(text, true)
    }

    /// Folds the pending romaji into the reading.
    ///
    /// A trailing `n` / `nn` is displayed as ん and therefore committed as ん; any other
    /// incomplete syllable (`k`, `ky`, `tch`) is kept verbatim so an Enter or F6/F7 commit never
    /// silently drops typed characters.
    fn absorb_pending_romaji(&mut self) {
        let pending = self.romaji.take_pending();
        if pending.is_empty() {
            return;
        }
        if pending == "n" || pending == "nn" {
            self.reading.push('ん');
        } else {
            self.reading.push_str(&pending);
        }
    }

    fn start_segment_conversion(
        &mut self,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
        engine_status: EngineStatus,
    ) -> UiUpdate {
        if !engine_status.is_usable() {
            return self
                .composing_ui(true)
                .aux("エンジン読み込み中…")
                .live_after(None);
        }
        self.absorb_pending_romaji();
        if self.reading.is_empty() {
            return self.empty_ui(false);
        }
        let engine_segments = converter.segments(&self.reading, context(surrounding_context));
        if engine_segments.is_empty() {
            return self.composing_ui(true);
        }
        self.adopt_segments(engine_segments, converter);
        self.inject_english_candidates(converter);
        self.focus_initial_segment(self.ambiguous_focus);
        self.state = SessionState::SegmentConverting;
        self.current_ui(true)
    }

    /// Replaces the segment list with the engine result, filling in candidates when missing.
    fn adopt_segments(
        &mut self,
        engine_segments: Vec<nayuta_engine::Segment>,
        converter: &dyn Converter,
    ) {
        let chars = self.reading_chars();
        let mut segments = Vec::with_capacity(engine_segments.len());
        for engine in engine_segments {
            let mut candidates = engine.candidates;
            let start = engine.start.min(chars.len());
            let end = engine.end.min(chars.len());
            if candidates.is_empty() {
                let span = span_string(&chars, start, end);
                candidates = converter.candidates_for(&span);
                if candidates.is_empty() {
                    candidates.push(span);
                }
            }
            if end > start {
                segments.push(Segment {
                    start,
                    end,
                    candidates,
                    ambiguous: engine.ambiguous,
                    ambiguity_score: engine.ambiguity_score,
                });
            }
        }
        self.selected = vec![0; segments.len()];
        self.segments = segments;
        self.focused = 0;
    }

    fn reading_chars(&self) -> Vec<char> {
        self.reading.chars().collect()
    }

    /// Re-queries the candidates of one segment after its span changed.
    fn requery_segment(&mut self, index: usize, converter: &dyn Converter) {
        let chars = self.reading_chars();
        let Some(segment) = self.segments.get(index).cloned() else {
            return;
        };
        let span = span_string(&chars, segment.start, segment.end);
        if span.is_empty() {
            return;
        }
        let mut candidates = converter.candidates_for(&span);
        if candidates.is_empty() {
            candidates.push(span);
        }
        if let Some(slot) = self.segments.get_mut(index) {
            slot.candidates = candidates;
            // The engine's ambiguity score is not recomputed for hand-edited spans; erring on the
            // side of "certain" keeps the ambiguity jump predictable after a resize.
            slot.ambiguous = false;
            slot.ambiguity_score = f32::NEG_INFINITY;
        }
        if let Some(selected) = self.selected.get_mut(index) {
            *selected = 0;
        }
    }

    fn extend_segment(&mut self, converter: &dyn Converter) {
        if self.segments.is_empty() {
            return;
        }
        let focused = self.focused.min(self.segments.len() - 1);
        let chars_len = self.reading.chars().count();
        let next = focused + 1;
        if next < self.segments.len() {
            self.segments[focused].end += 1;
            self.segments[next].start += 1;
            if self.segments[next].len() == 0 {
                self.segments.remove(next);
                if next < self.selected.len() {
                    self.selected.remove(next);
                }
            } else {
                self.requery_segment(next, converter);
            }
            self.requery_segment(focused, converter);
        } else if self.segments[focused].end < chars_len {
            self.segments[focused].end += 1;
            self.requery_segment(focused, converter);
        }
    }

    fn shrink_segment(&mut self, converter: &dyn Converter) {
        if self.segments.is_empty() {
            return;
        }
        let focused = self.focused.min(self.segments.len() - 1);
        if self.segments[focused].len() <= 1 {
            return;
        }
        let old_end = self.segments[focused].end;
        self.segments[focused].end = old_end - 1;
        let next = focused + 1;
        if next < self.segments.len() {
            self.segments[next].start = old_end - 1;
            self.requery_segment(next, converter);
        } else {
            self.segments.insert(
                next,
                Segment {
                    start: old_end - 1,
                    end: old_end,
                    candidates: Vec::new(),
                    ambiguous: false,
                    ambiguity_score: f32::NEG_INFINITY,
                },
            );
            self.selected.insert(next, 0);
            self.requery_segment(next, converter);
        }
        self.requery_segment(focused, converter);
    }

    fn cycle_candidate(&mut self, forward: bool) {
        let Some(segment) = self.segments.get(self.focused) else {
            return;
        };
        let count = segment.candidates.len();
        if count < 2 {
            return;
        }
        let current = self.selected_candidate(self.focused);
        self.selected[self.focused] = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
    }

    fn has_ambiguous_segment(&self) -> bool {
        self.segments.iter().any(|segment| segment.ambiguous)
    }

    fn has_live_candidates(&self) -> bool {
        self.state == SessionState::LiveConverted
            && self.live_ambiguous_candidates
            && self.has_ambiguous_segment()
    }

    fn focus_initial_segment(&mut self, ambiguous_focus: bool) {
        let ambiguous: Vec<bool> = self.segments.iter().map(|s| s.ambiguous).collect();
        let scores: Vec<f32> = self.segments.iter().map(|s| s.ambiguity_score).collect();
        self.focused = initial_segment_index(&ambiguous, &scores, ambiguous_focus);
    }

    /// Moves the focus to the next/previous ambiguous segment, else the next/previous segment.
    fn jump_ambiguous(&mut self, forward: bool) -> bool {
        let count = self.segments.len();
        if count == 0 {
            return false;
        }
        // Never re-select the current segment through the wrap-around.
        for offset in 1..count {
            let index = if forward {
                (self.focused + offset) % count
            } else {
                (self.focused + count - offset) % count
            };
            if self.segments[index].ambiguous {
                self.focused = index;
                return true;
            }
        }
        if forward && self.focused + 1 < count {
            self.focused += 1;
            return true;
        }
        if !forward && self.focused > 0 {
            self.focused -= 1;
            return true;
        }
        false
    }

    /// Applies `index` to the focused segment, then advances or commits.
    fn pick_candidate_index(
        &mut self,
        index: usize,
        surrounding_context: Option<&str>,
        converter: &dyn Converter,
    ) -> UiUpdate {
        let Some(segment) = self.segments.get(self.focused) else {
            return self.segment_ui(false);
        };
        if index >= segment.candidates.len() {
            return self.segment_ui(true);
        }
        self.selected[self.focused] = index;
        if self.segments.len() == 1 {
            let text = self.commit_segments(context(surrounding_context), converter);
            return self.commit_ui(text, true);
        }
        let ambiguous: Vec<bool> = self.segments.iter().map(|s| s.ambiguous).collect();
        if let Some(next) = next_segment_index(self.focused, &ambiguous, self.ambiguous_focus) {
            self.focused = next;
            self.segment_ui(true)
        } else {
            let text = self.commit_segments(context(surrounding_context), converter);
            self.commit_ui(text, true)
        }
    }

    /// Joins the selected surfaces, learns every segment and returns to `Idle`.
    fn commit_segments(&mut self, surrounding_context: &str, converter: &dyn Converter) -> String {
        let chars = self.reading_chars();
        let mut sentence = String::new();
        for (index, segment) in self.segments.iter().enumerate() {
            let chosen = self.selected_candidate(index);
            let reading = span_string(&chars, segment.start, segment.end);
            let surface = if segment.candidates.is_empty() {
                reading.clone()
            } else {
                segment.surface(chosen).to_string()
            };

            // Segment i > 0 is learned with the confirmed prefix of this sentence as its context,
            // which is what the scorer saw when it produced that hypothesis.
            let context = if index == 0 {
                surrounding_context.to_string()
            } else {
                format!("{surrounding_context}{sentence}")
            };

            sentence.push_str(&surface);

            let candidates: Vec<String> = segment
                .candidates
                .iter()
                .take(BERT_MAX_CANDIDATES)
                .cloned()
                .collect();
            // Only learn from the list as the model sees it: clamping `chosen` would train the
            // online learner on a different candidate than the one the user committed.
            if self.online_learning && !candidates.is_empty() && chosen < candidates.len() {
                converter.learn(&context, &reading, &candidates, chosen);
            }
        }
        self.reset_state();
        sentence
    }

    /// Learns a whole-sentence selection (used by `select_candidate` outside segment mode).
    fn learn_sentence(
        &self,
        surrounding_context: &str,
        reading: &str,
        candidates: &[String],
        chosen: usize,
        converter: &dyn Converter,
    ) {
        let trimmed: Vec<String> = candidates
            .iter()
            .take(BERT_MAX_CANDIDATES)
            .cloned()
            .collect();
        // `chosen >= trimmed.len()` covers both an empty list and a selection beyond the model's
        // candidate window (>= BERT_MAX_CANDIDATES): never substitute a different candidate.
        if !self.online_learning || chosen >= trimmed.len() {
            return;
        }
        converter.learn(surrounding_context, reading, &trimmed, chosen);
    }

    fn commit_reading_as_hiragana(&mut self) -> UiUpdate {
        self.absorb_pending_romaji();
        let text = std::mem::take(&mut self.reading);
        self.reset_state();
        if text.is_empty() {
            return self.empty_ui(false);
        }
        self.commit_ui(text, true)
    }

    fn commit_reading_as_katakana(&mut self) -> UiUpdate {
        self.absorb_pending_romaji();
        let text = hiragana_to_katakana(&std::mem::take(&mut self.reading));
        self.reset_state();
        if text.is_empty() {
            return self.empty_ui(false);
        }
        self.commit_ui(text, true)
    }

    fn reset_state(&mut self) {
        self.romaji.reset();
        self.reading.clear();
        self.raw_romaji.clear();
        self.state = SessionState::Idle;
        self.auto_latin = false;
        self.segments.clear();
        self.selected.clear();
        self.focused = 0;
    }

    // ----------------------------------------------------------- rendering

    fn current_ui(&self, handled: bool) -> UiUpdate {
        match self.state {
            SessionState::Idle => self.empty_ui(handled),
            SessionState::Composing => self.composing_ui(handled),
            SessionState::LatinComposing => self.latin_ui(handled),
            SessionState::LiveConverted if self.has_live_candidates() => self.segment_ui(handled),
            SessionState::LiveConverted => self.segments_ui(handled, None),
            SessionState::SegmentConverting => self.segment_ui(handled),
        }
    }

    fn latin_ui(&self, handled: bool) -> UiUpdate {
        let mut update = UiUpdate::passthrough().handled(handled);
        if !self.reading.is_empty() {
            update.preedit = vec![PreeditSpan {
                text: self.reading.clone(),
                style: PreeditStyle::Underline,
            }];
        }
        update.live_convert_after_ms = None;
        update
    }

    fn empty_ui(&self, handled: bool) -> UiUpdate {
        UiUpdate::passthrough().handled(handled)
    }

    fn commit_ui(&self, text: String, handled: bool) -> UiUpdate {
        UiUpdate::passthrough().handled(handled).commit(text)
    }

    fn composing_ui(&self, handled: bool) -> UiUpdate {
        let text = format!("{}{}", self.reading, self.romaji.pending_display());
        let mut update = UiUpdate::passthrough().handled(handled);
        if !text.is_empty() {
            update.preedit = vec![PreeditSpan {
                text,
                style: PreeditStyle::Underline,
            }];
        }
        if self.live_delay_ms > 0
            && !self.reading.is_empty()
            && self.romaji.is_ready_to_live_convert()
        {
            update.live_convert_after_ms = Some(self.live_delay_ms);
        }
        update
    }

    fn segment_ui(&self, handled: bool) -> UiUpdate {
        let candidates = self.segments.get(self.focused).map(|segment| {
            CandidateList::new(segment.candidates.clone(), self.selected_candidate(self.focused))
        });
        self.segments_ui(handled, candidates)
    }

    fn segments_ui(&self, handled: bool, candidates: Option<CandidateList>) -> UiUpdate {
        let mut update = UiUpdate::passthrough()
            .handled(handled)
            .preedit(self.segment_preedit())
            .candidates(candidates);
        update.live_convert_after_ms = None;
        update
    }

    fn segment_preedit(&self) -> Vec<PreeditSpan> {
        let show_focus = self.state == SessionState::SegmentConverting || self.has_live_candidates();
        self.segments
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                let style = if show_focus && index == self.focused {
                    PreeditStyle::Selected
                } else if segment.ambiguous {
                    PreeditStyle::Ambiguous
                } else {
                    PreeditStyle::Underline
                };
                PreeditSpan {
                    text: segment.surface(self.selected_candidate(index)).to_string(),
                    style,
                }
            })
            .collect()
    }
}

/// Reads `NAYUTA_LIVE_CONVERSION_MS`, falling back to [`DEFAULT_LIVE_DELAY_MS`].
pub fn live_delay_from_env() -> u32 {
    std::env::var(LIVE_DELAY_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_LIVE_DELAY_MS)
}

/// Converts `ascii` through [`RomajiState`] and returns `Some(kana)` only when every byte was
/// consumed cleanly into non-ASCII hiragana (no pending buffer, no leaked ASCII characters).
fn pure_hiragana_from_romaji(ascii: &str) -> Option<String> {
    let mut romaji = RomajiState::new();
    let mut out = String::new();
    for ch in ascii.chars() {
        out.push_str(&romaji.input(ch));
    }
    if !romaji.is_empty() || out.is_empty() || out.bytes().any(|b| b.is_ascii()) {
        return None;
    }
    Some(out)
}

/// Whether `reading` already contains an ASCII letter that could not be consumed as Japanese
/// romaji (e.g. `'c'` in `"cまけ"` for `cmake`, `'s'` in `"るs"` for `rust`).
fn has_romaji_break(reading: &str) -> bool {
    reading.bytes().any(|b| b.is_ascii_alphabetic())
}

/// Whether `c` should enter temporary Latin/English input mode (Shift + ASCII letter).
fn is_latin_trigger(c: char, shift: bool) -> bool {
    c.is_ascii_uppercase() || (shift && c.is_ascii_alphabetic())
}

/// Whether `c` is accepted while inside `LatinComposing` (printable ASCII letters, digits, symbols).
fn is_latin_char(c: char) -> bool {
    c.is_ascii_graphic()
}

/// Applies Shift to an ASCII letter while leaving digits/symbols untouched.
fn latin_char(c: char, shift: bool) -> char {
    if shift && c.is_ascii_lowercase() {
        c.to_ascii_uppercase()
    } else {
        c
    }
}

/// Whether `c` should be appended to the reading.
fn is_typing_char(c: char, key: &KeyEvent) -> bool {
    is_typing_char_for_typing(c, key.modifiers.shift)
}

fn is_typing_char_for_typing(c: char, shift: bool) -> bool {
    if !c.is_ascii() {
        return !c.is_control();
    }
    if is_romaji_char(c) {
        // Shift + letter is an uppercase command key, not romaji input.
        return !(shift && c.is_ascii_alphabetic());
    }
    false
}
