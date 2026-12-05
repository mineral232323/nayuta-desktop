//! Input session state machine: romaji → kana → live conversion → segment conversion.
//!
//! Implements `docs/PROTOCOL.md` §3.2. Every method returns a
//! [`UiUpdate`] so a frontend never needs to know about the internal state; it only renders what
//! it is given and arms its own timer when `live_convert_after_ms` is set.

use std::fmt;

use nayuta_engine::{Converter, BERT_MAX_CANDIDATES};
use nayuta_proto::{
    CandidateList, EngineStatus, KeyCode, KeyEvent, PreeditSpan, PreeditStyle, UiUpdate,
};

use crate::romaji::{is_romaji_char, RomajiState};

/// Live-conversion delay when neither the caller nor `NAYUTA_LIVE_CONVERSION_MS` sets one.
pub const DEFAULT_LIVE_DELAY_MS: u32 = 500;

/// Candidates per candidate-window page.
pub const DEFAULT_PAGE_SIZE: usize = 9;

/// Environment variable overriding [`DEFAULT_LIVE_DELAY_MS`].
pub const LIVE_DELAY_ENV: &str = "NAYUTA_LIVE_CONVERSION_MS";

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Start index in the reading (characters).
    pub start: usize,
    /// End index in the reading (characters, exclusive).
    pub end: usize,
    /// Candidate surfaces; index 0 is the adopted surface.
    pub candidates: Vec<String>,
    /// Whether the engine flagged this segment as a probable mis-conversion.
    pub ambiguous: bool,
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
    state: SessionState,
    segments: Vec<Segment>,
    selected: Vec<usize>,
    focused: usize,
    live_delay_ms: u32,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("state", &self.state)
            .field("reading", &self.reading)
            .field("pending", &self.romaji.pending())
            .field("segments", &self.segments.len())
            .field("focused", &self.focused)
            .field("live_delay_ms", &self.live_delay_ms)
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
    /// A session using `NAYUTA_LIVE_CONVERSION_MS` (default [DEFAULT_LIVE_DELAY_MS]).
    pub fn new() -> Self {
        Session::with_live_delay_ms(live_delay_from_env())
    }

    /// A session with an explicit live-conversion delay (`0` disables the timer).
    pub fn with_live_delay_ms(live_delay_ms: u32) -> Self {
        Session {
            romaji: RomajiState::new(),
            reading: String::new(),
            state: SessionState::Idle,
            segments: Vec::new(),
            selected: Vec::new(),
            focused: 0,
            live_delay_ms,
        }
    }

    /// Configured live-conversion delay in milliseconds.
    pub fn live_delay_ms(&self) -> u32 {
        self.live_delay_ms
    }

    /// Updates the live-conversion delay (`0` disables the timer).
    pub fn set_live_delay_ms(&mut self, live_delay_ms: u32) {
        self.live_delay_ms = live_delay_ms;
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
        match self.state {
            SessionState::Idle => self.key_idle(key),
            SessionState::Composing => {
                self.key_composing(key, surrounding_context, converter, engine_status)
            }
            SessionState::LatinComposing => self.key_latin(key),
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
        let converted: String = engine_segments
            .iter()
            .filter_map(|segment| segment.candidates.first())
            .cloned()
            .collect();
        if converted == self.reading {
            // Nothing to show yet: stay in Composing without re-arming the timer.
            return self.composing_ui(true).live_after(None);
        }

        self.adopt_segments(engine_segments, converter);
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

    // ------------------------------------------------------------- handlers

    fn key_idle(&mut self, key: &KeyEvent) -> UiUpdate {
        if key.modifiers.has_command() {
            return UiUpdate::passthrough();
        }
        match &key.code {
            KeyCode::Char(c) if is_latin_trigger(*c, key.modifiers.shift) => {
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

    fn key_latin(&mut self, key: &KeyEvent) -> UiUpdate {
        if key.modifiers.has_command() {
            return self.latin_ui(false);
        }
        match &key.code {
            KeyCode::Char(c) if is_latin_char(*c) => {
                self.reading.push(latin_char(*c, key.modifiers.shift));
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
            KeyCode::Char(c) if is_latin_trigger(*c, key.modifiers.shift) => {
                self.absorb_pending_romaji();
                let prev = std::mem::take(&mut self.reading);
                self.enter_latin(latin_char(*c, key.modifiers.shift), Some(prev))
            }
            KeyCode::Char(c) if is_typing_char(*c, key) => {
                self.begin_typing(*c);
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
                if self.romaji.backspace() {
                    return self.composing_ui(true);
                }
                if self.reading.pop().is_some() {
                    if self.reading.is_empty() {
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
            KeyCode::F6 => self.commit_reading_as_hiragana(),
            KeyCode::F7 => self.commit_reading_as_katakana(),
            KeyCode::Space | KeyCode::Henkan => {
                if !self.romaji.is_ready_to_convert() {
                    // An incomplete syllable ("k", "ky") cannot be converted yet; keeping it in
                    // Composing avoids stranding it in the romaji buffer during segment mode.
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
        match &key.code {
            KeyCode::Char(c) if is_latin_trigger(*c, key.modifiers.shift) => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.enter_latin(latin_char(*c, key.modifiers.shift), Some(text))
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
            KeyCode::Enter => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.commit_ui(text, true)
            }
            KeyCode::Space | KeyCode::Down => {
                self.state = SessionState::SegmentConverting;
                self.focused = 0;
                self.current_ui(true)
            }
            KeyCode::Tab => {
                self.state = SessionState::SegmentConverting;
                self.focused = self
                    .first_ambiguous(0)
                    .unwrap_or(0);
                self.current_ui(true)
            }
            KeyCode::Escape | KeyCode::Backspace => {
                self.state = SessionState::Composing;
                self.segments.clear();
                self.selected.clear();
                self.focused = 0;
                self.composing_ui(true)
            }
            KeyCode::F6 => self.commit_reading_as_hiragana(),
            KeyCode::F7 => self.commit_reading_as_katakana(),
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
            KeyCode::Char(c) if is_latin_trigger(*c, shift) => {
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
            KeyCode::Enter => {
                let text = self.commit_segments(context(surrounding_context), converter);
                self.commit_ui(text, true)
            }
            KeyCode::Escape | KeyCode::Backspace => {
                self.state = SessionState::Composing;
                self.segments.clear();
                self.selected.clear();
                self.focused = 0;
                self.composing_ui(true)
            }
            KeyCode::F6 => self.commit_reading_as_hiragana(),
            KeyCode::F7 => self.commit_reading_as_katakana(),
            _ => self.segment_ui(false),
        }
    }

    // ------------------------------------------------------------- helpers

    /// Appends one typed character (romaji or full-width kana) to the reading.
    fn begin_typing(&mut self, c: char) {
        if is_romaji_char(c) {
            let kana = self.romaji.input(c);
            self.reading.push_str(&kana);
        } else {
            self.reading.push(c);
        }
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

    fn first_ambiguous(&self, from: usize) -> Option<usize> {
        (from..self.segments.len()).find(|index| self.segments[*index].ambiguous)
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
        let next_ambiguous = self
            .segments
            .iter()
            .enumerate()
            .skip(self.focused + 1)
            .find(|(_, segment)| segment.ambiguous)
            .map(|(index, _)| index);
        if let Some(next) = next_ambiguous {
            self.focused = next;
        } else if self.focused + 1 < self.segments.len() {
            self.focused += 1;
        } else {
            let text = self.commit_segments(context(surrounding_context), converter);
            return self.commit_ui(text, true);
        }
        self.segment_ui(true)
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
            if !candidates.is_empty() && chosen < candidates.len() {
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
        if chosen >= trimmed.len() {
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
        self.state = SessionState::Idle;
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
        self.segments
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                let style = if self.state == SessionState::SegmentConverting
                    && index == self.focused
                {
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
