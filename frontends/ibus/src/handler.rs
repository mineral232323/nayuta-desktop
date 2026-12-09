//! The daemon-independent engine state machine.
//!
//! Every IBus method funnels into [`EngineHandler`]: it translates the key, performs exactly one
//! request against the daemon, and renders the returned `UiUpdate` as [`EngineEvent`]s. It owns no
//! D-Bus object and no async runtime, so it is exercised directly by the unit tests.

use nayuta_proto::keymap::{Action, Ctx, KeyName, Keymap, Resolution};
use nayuta_proto::{InputMode, KeyCode, KeyEvent, SessionId, UiUpdate};

use crate::backend::Backend;
use crate::events::{EngineEvent, EventSink};
use crate::keysym;
use crate::types::{char_len, IBusLookupTable, IBusText};

/// How many characters of confirmed text before the cursor are sent as surrounding context.
pub const MAX_SURROUNDING_CHARS: usize = 64;

/// How many characters of confirmed text after the cursor are sent as right context.
pub const MAX_RIGHT_CONTEXT_CHARS: usize = 32;

/// One pending live-conversion timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRequest {
    /// Timer generation; a later update invalidates it.
    pub generation: u64,
    /// Delay requested by the daemon.
    pub after_ms: u32,
}

/// The IBus engine's logic, independent of the bus and of the daemon transport.
pub struct EngineHandler<B: Backend, S: EventSink> {
    backend: B,
    sink: S,
    session: Option<SessionId>,
    surrounding: Option<String>,
    surrounding_after: Option<String>,
    live_generation: u64,
    live_armed: Option<u32>,
    preedit_visible: bool,
    lookup_visible: bool,
    aux_visible: bool,
    enabled: bool,
    keymap: Keymap,
    mode: InputMode,
}

impl<B: Backend, S: EventSink> EngineHandler<B, S> {
    /// Handler sending to `sink` and asking `backend` for conversions.
    pub fn new(backend: B, sink: S) -> Self {
        EngineHandler {
            backend,
            sink,
            session: None,
            surrounding: None,
            surrounding_after: None,
            live_generation: 0,
            live_armed: None,
            preedit_visible: false,
            lookup_visible: false,
            aux_visible: false,
            enabled: true,
            keymap: Keymap::default(),
            mode: InputMode::Hiragana,
        }
    }

    /// Replaces the mode-key map (from `NayutaConfig::keymap` via `GetConfig`).
    ///
    /// The IBus engine never reads `config.toml` itself: the daemon owns the file and hands the
    /// sanitized map over, so a desktop session and the daemon can never disagree.
    pub fn set_keymap(&mut self, keymap: Keymap) {
        self.keymap = keymap;
    }

    /// The mode-key map in use.
    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// The mode the daemon last reported.
    pub fn input_mode(&self) -> InputMode {
        self.mode
    }

    /// The event sink.
    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// Mutable access to the event sink (drains a [`crate::events::RecordingSink`]).
    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Current daemon session, if one was created.
    pub fn session(&self) -> Option<SessionId> {
        self.session
    }

    /// Pending live-conversion timer, to be scheduled by the caller.
    pub fn live_request(&self) -> Option<LiveRequest> {
        self.live_armed.map(|after_ms| LiveRequest {
            generation: self.live_generation,
            after_ms,
        })
    }

    /// Records the surrounding text reported by IBus.
    ///
    /// Only `cursor_pos` characters before the cursor matter, and the daemon caps its context at
    /// 64 characters, so this keeps a UTF-8 safe suffix instead of a byte slice.
    pub fn set_surrounding_text(&mut self, text: &str, cursor_pos: u32) {
        let cursor = cursor_pos as usize;
        let before: Vec<char> = text.chars().take(cursor).collect();
        let start = before.len().saturating_sub(MAX_SURROUNDING_CHARS);
        self.surrounding = Some(before[start..].iter().collect());
        // The refiner also sees what follows the cursor, up to the end of the line.
        self.surrounding_after = Some(
            text.chars()
                .skip(cursor)
                .take_while(|c| *c != '\n' && *c != '\r')
                .take(MAX_RIGHT_CONTEXT_CHARS)
                .collect(),
        );
    }

    /// Forgets the surrounding text (focus moved to unknown ground).
    pub fn clear_surrounding_text(&mut self) {
        self.surrounding = None;
        self.surrounding_after = None;
    }

    fn context(&self) -> Option<String> {
        self.surrounding.clone()
    }

    fn context_after(&self) -> Option<String> {
        self.surrounding_after
            .clone()
            .filter(|value| !value.is_empty())
    }

    fn ensure_session(&mut self) -> Option<SessionId> {
        if let Some(session) = self.session {
            return Some(session);
        }
        let session = self.backend.create_session()?;
        self.session = Some(session);
        Some(session)
    }

    fn fail(&mut self) {
        // The daemon went away (or restarted): the next key creates a fresh session.
        self.session = None;
        self.live_armed = None;
    }

    /// Handles one IBus `ProcessKeyEvent`, returning the method's boolean reply.
    pub fn process_keyval(&mut self, keyval: u32, state: u32) -> bool {
        match keysym::translate(keyval, state) {
            Some(key) => self.process_key(&key),
            None => false,
        }
    }

    /// Loads the mode-key map from the daemon (best effort, called on every `FocusIn`).
    ///
    /// A failure keeps the map in use: a missing daemon must not change how keys behave.
    pub fn reload_keymap(&mut self) {
        if let Some(keymap) = self.backend.keymap() {
            self.keymap = keymap;
        }
    }

    /// Handles one already-translated key press.
    pub fn process_key(&mut self, key: &KeyEvent) -> bool {
        if !self.enabled {
            return false;
        }
        // Mode keys are resolved before the `has_command` guard: a user who binds `Ctrl+Space`
        // must get it even though every other Ctrl combination belongs to the application.
        if let Some(action) = self.mode_action(key) {
            return self.apply_mode_action(action);
        }
        if key.modifiers.has_command() {
            return false;
        }
        let Some(session) = self.ensure_session() else {
            return false;
        };
        let context = self.context();
        let context_after = self.context_after();
        let Some(update) = self
            .backend
            .process_key(session, key, context.as_deref(), context_after.as_deref())
        else {
            self.fail();
            return false;
        };
        let handled = update.handled;
        self.apply(update);
        handled
    }

    /// The mode action bound to `key`, if any.
    fn mode_action(&self, key: &KeyEvent) -> Option<Action> {
        let name = KeyName::from_key_code(&key.code)?;
        let ctx = Ctx {
            open: self.mode.is_composing(),
            composing: self.preedit_visible,
        };
        match self.keymap.resolve(name, key.modifiers, ctx) {
            Resolution::Consume(action) => Some(action),
            Resolution::Pass => None,
        }
    }

    /// Switches the daemon (and the engine) to the mode `action` asks for.
    ///
    /// The daemon commits a pending composition itself, so a mode key pressed mid-composition
    /// commits instead of dropping the preedit.
    fn apply_mode_action(&mut self, action: Action) -> bool {
        let target = match action {
            Action::ToggleOpen => self.mode.toggled(),
            Action::ToAlphanumeric => InputMode::Alphanumeric,
            Action::ToHiragana | Action::ToHiraganaOnly => InputMode::Hiragana,
        };
        let Some(session) = self.ensure_session() else {
            return false;
        };
        let Some(update) = self.backend.set_input_mode(session, target) else {
            self.fail();
            return false;
        };
        self.mode = update.mode.unwrap_or(target);
        self.apply(update);
        true
    }

    /// Fires the live-conversion timer `generation`.
    pub fn on_live_timer(&mut self, generation: u64) -> bool {
        if generation != self.live_generation || !self.enabled {
            return false;
        }
        self.live_armed = None;
        let Some(session) = self.ensure_session() else {
            return false;
        };
        let context = self.context();
        let context_after = self.context_after();
        let Some(update) = self
            .backend
            .trigger_live_convert(session, context.as_deref(), context_after.as_deref())
        else {
            self.fail();
            return false;
        };
        let handled = update.handled;
        self.apply(update);
        handled
    }

    /// Handles `CandidateClicked`.
    pub fn select_candidate(&mut self, index: u32) -> bool {
        let Some(session) = self.session else {
            return false;
        };
        let context = self.context();
        let context_after = self.context_after();
        let Some(update) = self
            .backend
            .select_candidate(
                session,
                index as usize,
                context.as_deref(),
                context_after.as_deref(),
            )
        else {
            self.fail();
            return false;
        };
        let handled = update.handled;
        self.apply(update);
        handled
    }

    /// Handles `PageUp`.
    pub fn page_up(&mut self) -> bool {
        self.process_key(&KeyEvent::plain(KeyCode::PageUp))
    }

    /// Handles `PageDown`.
    pub fn page_down(&mut self) -> bool {
        self.process_key(&KeyEvent::plain(KeyCode::PageDown))
    }

    /// Handles `CursorUp`.
    pub fn cursor_up(&mut self) -> bool {
        self.process_key(&KeyEvent::plain(KeyCode::Up))
    }

    /// Handles `CursorDown`.
    pub fn cursor_down(&mut self) -> bool {
        self.process_key(&KeyEvent::plain(KeyCode::Down))
    }

    /// Handles `FocusIn`.
    pub fn focus_in(&mut self) {
        self.clear_surrounding_text();
        // The window the user just switched to is also the natural moment to pick up a keymap the
        // settings app changed; doing it here keeps every key press free of extra IPC.
        self.reload_keymap();
    }

    /// Handles `FocusOut`.
    pub fn focus_out(&mut self) {
        let Some(session) = self.session else {
            self.clear_ui();
            return;
        };
        match self.backend.focus_out(session) {
            Some(update) => self.apply(update),
            None => {
                self.fail();
                self.clear_ui();
            }
        }
    }

    /// Handles `Reset`.
    pub fn reset(&mut self) {
        let Some(session) = self.session else {
            self.clear_ui();
            return;
        };
        match self.backend.reset(session) {
            Some(update) => self.apply(update),
            None => {
                self.fail();
                self.clear_ui();
            }
        }
    }

    /// Handles `Enable`.
    pub fn enable(&mut self) {
        self.enabled = true;
    }

    /// Handles `Disable`.
    pub fn disable(&mut self) {
        self.enabled = false;
        self.reset();
    }

    /// Handles `Destroy`: releases the session and the visible UI objects.
    pub fn destroy(&mut self) {
        if let Some(session) = self.session.take() {
            self.backend.destroy_session(session);
        }
        self.clear_ui();
    }

    /// Turns a `UiUpdate` into the events IBus needs.
    fn apply(&mut self, update: UiUpdate) {
        // Any new update invalidates a timer armed by an earlier one.
        self.live_generation += 1;
        self.live_armed = update.live_convert_after_ms;

        if let Some(text) = update.commit_text {
            if !text.is_empty() {
                self.sink.emit(EngineEvent::CommitText(IBusText::new(text)));
            }
        }

        if update.preedit.is_empty() {
            if self.preedit_visible {
                self.preedit_visible = false;
                self.sink.emit(EngineEvent::HidePreeditText);
            }
        } else {
            let text = IBusText::for_preedit(&update.preedit);
            let total_chars = char_len(&text.text);
            let cursor_pos = update
                .preedit_cursor
                .map_or(total_chars, |pos| (pos as u32).min(total_chars));
            if !self.preedit_visible {
                self.preedit_visible = true;
                self.sink.emit(EngineEvent::ShowPreeditText);
            }
            self.sink.emit(EngineEvent::UpdatePreeditText {
                text,
                cursor_pos,
                visible: true,
            });
        }

        match update.aux_text.filter(|text| !text.is_empty()) {
            Some(text) => {
                self.aux_visible = true;
                self.sink.emit(EngineEvent::UpdateAuxiliaryText {
                    text: IBusText::new(text),
                    visible: true,
                });
            }
            None if self.aux_visible => {
                self.aux_visible = false;
                self.sink.emit(EngineEvent::HideAuxiliaryText);
            }
            None => {}
        }

        match update.candidates.filter(|list| !list.items.is_empty()) {
            Some(list) => {
                self.lookup_visible = true;
                self.sink.emit(EngineEvent::UpdateLookupTable {
                    table: IBusLookupTable::from_candidates(&list),
                    visible: true,
                });
            }
            None if self.lookup_visible => {
                self.lookup_visible = false;
                self.sink.emit(EngineEvent::HideLookupTable);
            }
            None => {}
        }
    }

    fn clear_ui(&mut self) {
        self.live_generation += 1;
        self.live_armed = None;
        if self.preedit_visible {
            self.preedit_visible = false;
            self.sink.emit(EngineEvent::HidePreeditText);
        }
        if self.aux_visible {
            self.aux_visible = false;
            self.sink.emit(EngineEvent::HideAuxiliaryText);
        }
        if self.lookup_visible {
            self.lookup_visible = false;
            self.sink.emit(EngineEvent::HideLookupTable);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::RecordingSink;
    use nayuta_proto::{
        CandidateList, Modifiers, PreeditSpan, PreeditStyle,
    };
    use std::collections::VecDeque;

    #[derive(Debug, Default)]
    struct MockBackend {
        keys: Vec<KeyEvent>,
        modes: Vec<InputMode>,
        keymap: Option<Keymap>,
        updates: VecDeque<Option<UiUpdate>>,
        live_updates: VecDeque<Option<UiUpdate>>,
        selected: Vec<usize>,
        resets: usize,
        focus_outs: usize,
        sessions: usize,
        destroyed: Vec<SessionId>,
        surrounding: Vec<Option<String>>,
        surrounding_after: Vec<Option<String>>,
    }

    impl MockBackend {
        fn with_updates(updates: impl IntoIterator<Item = UiUpdate>) -> Self {
            MockBackend {
                updates: updates.into_iter().map(Some).collect(),
                ..MockBackend::default()
            }
        }

        fn next(&mut self) -> Option<UiUpdate> {
            self.updates.pop_front().flatten()
        }
    }

    impl Backend for MockBackend {
        fn create_session(&mut self) -> Option<SessionId> {
            self.sessions += 1;
            Some(self.sessions as SessionId)
        }

        fn destroy_session(&mut self, session: SessionId) {
            self.destroyed.push(session);
        }

        fn process_key(
            &mut self,
            _session: SessionId,
            key: &KeyEvent,
            surrounding_context: Option<&str>,
            surrounding_context_after: Option<&str>,
        ) -> Option<UiUpdate> {
            self.keys.push(key.clone());
            self.surrounding
                .push(surrounding_context.map(str::to_owned));
            self.surrounding_after
                .push(surrounding_context_after.map(str::to_owned));
            self.next()
        }

        fn trigger_live_convert(
            &mut self,
            _session: SessionId,
            surrounding_context: Option<&str>,
            surrounding_context_after: Option<&str>,
        ) -> Option<UiUpdate> {
            self.surrounding
                .push(surrounding_context.map(str::to_owned));
            self.surrounding_after
                .push(surrounding_context_after.map(str::to_owned));
            self.live_updates.pop_front().flatten()
        }

        fn select_candidate(
            &mut self,
            _session: SessionId,
            index: usize,
            _surrounding_context: Option<&str>,
            _surrounding_context_after: Option<&str>,
        ) -> Option<UiUpdate> {
            self.selected.push(index);
            Some(UiUpdate::passthrough().handled(true))
        }

        fn focus_out(&mut self, _session: SessionId) -> Option<UiUpdate> {
            self.focus_outs += 1;
            Some(UiUpdate::passthrough().live_after(None))
        }

        fn reset(&mut self, _session: SessionId) -> Option<UiUpdate> {
            self.resets += 1;
            Some(UiUpdate::passthrough().live_after(None))
        }

        fn set_input_mode(
            &mut self,
            _session: SessionId,
            mode: InputMode,
        ) -> Option<UiUpdate> {
            self.modes.push(mode);
            Some(UiUpdate::passthrough().handled(true).mode(mode))
        }

        fn keymap(&mut self) -> Option<Keymap> {
            self.keymap.clone()
        }
    }

    #[test]
    fn a_bound_mode_key_switches_the_daemon_and_reports_the_mode() {
        use nayuta_proto::keymap::{Binding, Chord};
        use nayuta_proto::Modifiers;

        let mut engine = handler(MockBackend::default());
        // Ctrl+Space is unbound by default: it belongs to the application.
        let ctrl_space = KeyEvent {
            code: KeyCode::Space,
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        };
        assert!(!engine.process_key(&ctrl_space));
        assert!(engine.backend.modes.is_empty());

        // Bound explicitly, the same chord is the IME's.
        let mut keymap = Keymap::default();
        keymap.bindings.insert(
            0,
            Binding {
                chord: Chord::ctrl(KeyName::Space),
                action: Action::ToggleOpen,
            },
        );
        engine.set_keymap(keymap);
        assert!(engine.process_key(&ctrl_space));
        assert_eq!(engine.backend.modes, vec![InputMode::Alphanumeric]);
        assert_eq!(engine.input_mode(), InputMode::Alphanumeric);

        // A second press toggles back, and the mode keys keep working in direct input
        // (otherwise 英数 would be a one-way door).
        assert!(engine.process_key(&ctrl_space));
        assert_eq!(engine.backend.modes.last(), Some(&InputMode::Hiragana));
    }

    #[test]
    fn half_width_full_width_key_toggles_and_keeps_its_default_action() {
        let mut engine = handler(MockBackend::default());
        let key = KeyEvent::plain(KeyCode::HiraganaKatakana);
        assert!(engine.process_key(&key));
        assert_eq!(engine.backend.modes, vec![InputMode::Alphanumeric]);
        assert!(engine.process_key(&key));
        assert_eq!(engine.backend.modes.last(), Some(&InputMode::Hiragana));
    }

    #[test]
    fn eisu_closes_and_henkan_opens_by_direction() {
        let mut engine = handler(MockBackend::default());
        assert!(engine.process_key(&KeyEvent::plain(KeyCode::Eisu)));
        assert_eq!(engine.backend.modes, vec![InputMode::Alphanumeric]);
        // かな is not a default binding; 無変換/変換 stay with the daemon key handling.
        assert!(engine.process_key(&KeyEvent::plain(KeyCode::HiraganaKatakana)));
        assert_eq!(engine.backend.modes.last(), Some(&InputMode::Hiragana));
    }

    #[test]
    fn mode_keys_are_not_sent_to_the_daemon_as_typing() {
        let mut engine = handler(MockBackend::default());
        assert!(engine.process_key(&KeyEvent::plain(KeyCode::HiraganaKatakana)));
        assert!(engine.backend.keys.is_empty(), "mode keys are not keystrokes");
    }

    fn handler(backend: MockBackend) -> EngineHandler<MockBackend, RecordingSink> {
        EngineHandler::new(backend, RecordingSink::new())
    }

    fn preedit(spans: &[(&str, PreeditStyle)]) -> Vec<PreeditSpan> {
        spans
            .iter()
            .map(|(text, style)| PreeditSpan {
                text: (*text).to_string(),
                style: *style,
            })
            .collect()
    }

    #[test]
    fn keys_pass_through_when_the_daemon_is_unreachable() {
        let mut handler = handler(MockBackend::default());
        assert!(!handler.process_keyval(u32::from(b'a'), 0));
        assert!(handler.sink().events().is_empty());
        assert_eq!(handler.live_request(), None);
    }

    #[test]
    fn composing_emits_preedit_events_and_arms_the_timer() {
        let update = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("きょう", PreeditStyle::Underline)]))
            .live_after(Some(500));
        let mut handler = handler(MockBackend::with_updates([update]));
        assert!(handler.process_keyval(u32::from(b'u'), 0));

        let events = handler.sink().events();
        assert!(matches!(events[0], EngineEvent::ShowPreeditText));
        let EngineEvent::UpdatePreeditText { text, cursor_pos, .. } = &events[1] else {
            panic!("expected preedit update, got {events:?}");
        };
        assert_eq!(text.text, "きょう");
        assert_eq!(*cursor_pos, 3);
        assert_eq!(text.attributes.attributes.len(), 1);
        assert_eq!(handler.live_request().map(|r| r.after_ms), Some(500));
    }

    #[test]
    fn a_stale_timer_does_not_convert() {
        let first = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("きょ", PreeditStyle::Underline)]))
            .live_after(Some(500));
        let second = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("きょう", PreeditStyle::Underline)]))
            .live_after(Some(500));
        let mut handler = handler(MockBackend::with_updates([first, second]));
        handler.process_keyval(u32::from(b'o'), 0);
        let stale = handler.live_request().expect("armed");
        handler.process_keyval(u32::from(b'u'), 0);
        assert!(!handler.on_live_timer(stale.generation));
        assert_eq!(handler.live_request().map(|r| r.generation), Some(stale.generation + 1));
    }

    #[test]
    fn the_timer_triggers_a_live_conversion() {
        let composing = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("きょう", PreeditStyle::Underline)]))
            .live_after(Some(500));
        let converted = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("今日", PreeditStyle::Underline)]));
        let mut backend = MockBackend::with_updates([composing]);
        backend.live_updates.push_back(Some(converted));
        let mut handler = handler(backend);
        handler.process_keyval(u32::from(b'u'), 0);
        let request = handler.live_request().expect("armed");
        handler.sink_mut().take();

        assert!(handler.on_live_timer(request.generation));
        let events = handler.sink_mut().take();
        let EngineEvent::UpdatePreeditText { text, .. } = &events[0] else {
            panic!("expected preedit update, got {events:?}");
        };
        assert_eq!(text.text, "今日");
        assert_eq!(handler.live_request(), None);
    }

    #[test]
    fn commit_events_hide_the_preedit_and_lookup_table() {
        let converting = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("今日", PreeditStyle::Underline)]))
            .candidates(Some(CandidateList::new(
                vec!["今日".to_string(), "京".to_string()],
                0,
            )));
        let committed = UiUpdate::passthrough().handled(true).commit("今日");
        let mut handler = handler(MockBackend::with_updates([converting, committed]));
        handler.process_keyval(u32::from(b' '), 0);
        assert!(matches!(
            handler.sink().events().last(),
            Some(EngineEvent::UpdateLookupTable { .. })
        ));
        handler.sink_mut().take();

        assert!(handler.process_keyval(crate::keysym::key::RETURN, 0));
        let events = handler.sink_mut().take();
        assert_eq!(events[0], EngineEvent::CommitText(IBusText::new("今日")));
        assert_eq!(events[1], EngineEvent::HidePreeditText);
        assert_eq!(events[2], EngineEvent::HideLookupTable);
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn candidate_click_selects_the_clicked_index() {
        let update = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("今日", PreeditStyle::Underline)]))
            .live_after(None);
        let mut handler = handler(MockBackend::with_updates([update]));
        // Without a session a click is ignored.
        assert!(!handler.select_candidate(3));
        let _ = handler.process_keyval(u32::from(b'a'), 0);
        assert!(handler.select_candidate(3));
        assert_eq!(handler.backend.selected, vec![3]);
    }

    #[test]
    fn aux_text_is_shown_and_hidden() {
        let loading = UiUpdate::passthrough().handled(true).aux("loading");
        let ready = UiUpdate::passthrough().handled(true);
        let mut handler = handler(MockBackend::with_updates([loading, ready]));
        handler.process_keyval(u32::from(b'a'), 0);
        assert!(matches!(
            handler.sink().events()[0],
            EngineEvent::UpdateAuxiliaryText { .. }
        ));
        handler.sink_mut().take();
        handler.process_keyval(u32::from(b'b'), 0);
        assert_eq!(handler.sink_mut().take(), vec![EngineEvent::HideAuxiliaryText]);
    }

    #[test]
    fn command_modifiers_never_reach_the_daemon() {
        let mut handler = handler(MockBackend::default());
        let ctrl_a = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        };
        assert!(!handler.process_key(&ctrl_a));
        assert!(handler.backend.keys.is_empty());
        assert!(handler.sink().events().is_empty());
    }

    #[test]
    fn releases_and_unknown_keysyms_pass_through() {
        let mut handler = handler(MockBackend::default());
        assert!(!handler.process_keyval(
            u32::from(b'a'),
            keysym::IBUS_RELEASE_MASK
        ));
        assert!(!handler.process_keyval(0x0ffd, 0));
        assert!(handler.backend.keys.is_empty());
    }

    #[test]
    fn surrounding_text_keeps_a_utf8_safe_suffix() {
        let mut handler = handler(MockBackend::with_updates([UiUpdate::passthrough()]));
        let text: String = std::iter::repeat_n("あ", MAX_SURROUNDING_CHARS + 36).collect();
        handler.set_surrounding_text(&text, (MAX_SURROUNDING_CHARS + 36) as u32);
        handler.process_keyval(u32::from(b'a'), 0);
        let context = handler.backend.surrounding[0]
            .as_deref()
            .expect("context is forwarded");
        assert_eq!(context.chars().count(), MAX_SURROUNDING_CHARS);
        assert_eq!(context, "あ".repeat(MAX_SURROUNDING_CHARS));

        // A cursor in the middle only sends the part before it.
        handler.set_surrounding_text("今日はいい天気", 3);
        handler.process_keyval(u32::from(b'i'), 0);
        assert_eq!(handler.backend.surrounding[1].as_deref(), Some("今日は"));
    }

    #[test]
    fn right_context_is_the_text_after_the_cursor_up_to_the_line_break() {
        let mut handler = handler(MockBackend::with_updates([
            UiUpdate::passthrough(),
            UiUpdate::passthrough(),
        ]));
        handler.set_surrounding_text("今日は/いい天気\nあした", 3);
        handler.process_keyval(u32::from(b'a'), 0);
        assert_eq!(
            handler.backend.surrounding_after[0].as_deref(),
            Some("/いい天気"),
            "the right context stops at the newline"
        );

        // Only the first 32 characters are sent.
        let long: String = std::iter::repeat_n("う", MAX_RIGHT_CONTEXT_CHARS + 8).collect();
        handler.set_surrounding_text(&long, 0);
        handler.process_keyval(u32::from(b'i'), 0);
        assert_eq!(
            handler.backend.surrounding_after[1]
                .as_deref()
                .map(str::chars)
                .map(Iterator::count),
            Some(MAX_RIGHT_CONTEXT_CHARS)
        );
    }

    #[test]
    fn reset_and_focus_out_clear_the_visible_ui() {
        let composing = UiUpdate::passthrough()
            .handled(true)
            .preedit(preedit(&[("きょう", PreeditStyle::Underline)]))
            .live_after(Some(500));
        let mut handler = handler(MockBackend::with_updates([composing]));
        handler.process_keyval(u32::from(b'u'), 0);
        handler.sink_mut().take();

        handler.focus_out();
        assert_eq!(handler.backend.focus_outs, 1);
        assert_eq!(handler.sink_mut().take(), vec![EngineEvent::HidePreeditText]);
        assert_eq!(handler.live_request(), None);

        handler.reset();
        assert_eq!(handler.backend.resets, 1);
    }

    #[test]
    fn destroy_releases_the_daemon_session() {
        let update = UiUpdate::passthrough().handled(true);
        let mut handler = handler(MockBackend::with_updates([update]));
        handler.process_keyval(u32::from(b'a'), 0);
        let session = handler.session().expect("session");
        handler.destroy();
        assert_eq!(handler.backend.destroyed, vec![session]);
        assert_eq!(handler.session(), None);
    }

    #[test]
    fn surrounding_context_is_forwarded_verbatim() {
        let update = UiUpdate::passthrough().handled(true);
        let mut handler = handler(MockBackend::with_updates([update]));
        handler.set_surrounding_text("今日は", 3);
        handler.process_keyval(u32::from(b'a'), 0);
        assert_eq!(
            handler.backend.surrounding[0].as_deref(),
            Some("今日は")
        );
    }
}
