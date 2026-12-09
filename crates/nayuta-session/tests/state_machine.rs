//! End-to-end checks of the `Session` state machine against a scripted converter.

use std::collections::HashMap;
use std::sync::Mutex;

use nayuta_engine::{Converter, EnglishWordList, Segment as EngineSegment};
use nayuta_proto::{EngineStatus, InputMode, KeyCode, KeyEvent, Modifiers, PreeditStyle, UiUpdate};
use nayuta_session::{AutoEnglishMode, RomajiState, Session, SessionState};

/// (context, reading, candidates, chosen) recorded by every `learn` call.
type Learned = (String, String, Vec<String>, usize);
/// (character length, candidate surfaces, ambiguous, ambiguity_score) for a scripted segment.
type ScoredSegmentSpec = (usize, Vec<String>, bool, f32);

/// Converter whose segmentations and candidates are scripted per reading.
#[derive(Debug, Default)]
struct MockConverter {
    /// reading → (segment character lengths, candidates, ambiguous)
    segmentations: HashMap<String, Vec<(usize, Vec<String>, bool)>>,
    /// reading → (segment character lengths, candidates, ambiguous, ambiguity_score)
    scored_segmentations: HashMap<String, Vec<ScoredSegmentSpec>>,
    /// reading → candidate surfaces
    candidates: HashMap<String, Vec<String>>,
    /// reading → whole-sentence candidates
    sentences: HashMap<String, Vec<String>>,
    english_words: Option<EnglishWordList>,
    learned: Mutex<Vec<Learned>>,
    remembered: Mutex<Vec<(String, String)>>,
    /// Right contexts the session passed to the converter, in call order.
    right_contexts: Mutex<Vec<String>>,
}

impl MockConverter {
    fn with_segments(reading: &str, spec: Vec<(usize, Vec<String>, bool)>) -> Self {
        let mut mock = MockConverter::default();
        mock.segmentations.insert(reading.to_string(), spec);
        mock
    }

    fn with_scored_segments(reading: &str, spec: Vec<ScoredSegmentSpec>) -> Self {
        let mut mock = MockConverter::default();
        mock.scored_segmentations.insert(reading.to_string(), spec);
        mock
    }

    fn with_english(words: &[&str]) -> Self {
        MockConverter {
            english_words: Some(EnglishWordList::from_words(words)),
            ..MockConverter::default()
        }
    }

    fn learned(&self) -> Vec<Learned> {
        self.learned.lock().unwrap().clone()
    }

    fn remembered(&self) -> Vec<(String, String)> {
        self.remembered.lock().unwrap().clone()
    }
}

impl Converter for MockConverter {
    fn convert_with_right_context(
        &self,
        reading: &str,
        context: &str,
        right_context: &str,
    ) -> Vec<String> {
        self.right_contexts
            .lock()
            .unwrap()
            .push(right_context.to_string());
        self.convert(reading, context)
    }

    fn segments_with_right_context(
        &self,
        reading: &str,
        context: &str,
        right_context: &str,
    ) -> Vec<EngineSegment> {
        self.right_contexts
            .lock()
            .unwrap()
            .push(right_context.to_string());
        self.segments(reading, context)
    }

    fn convert(&self, reading: &str, _context: &str) -> Vec<String> {
        self.sentences
            .get(reading)
            .cloned()
            .unwrap_or_else(|| vec![reading.to_string()])
    }

    fn segments(&self, reading: &str, _context: &str) -> Vec<EngineSegment> {
        let chars: Vec<char> = reading.chars().collect();
        if let Some(spec) = self.scored_segmentations.get(reading) {
            let mut start = 0;
            let mut out = Vec::new();
            for (len, candidates, ambiguous, score) in spec {
                let end = (start + len).min(chars.len());
                out.push(EngineSegment {
                    start,
                    end,
                    candidates: candidates.clone(),
                    ambiguous: *ambiguous,
                    ambiguity_score: *score,
                });
                start = end;
            }
            return out;
        }
        let Some(spec) = self.segmentations.get(reading) else {
            return vec![EngineSegment {
                start: 0,
                end: chars.len(),
                candidates: self.candidates_for(reading),
                ambiguous: false,
                ambiguity_score: f32::NEG_INFINITY,
            }];
        };
        let mut start = 0;
        let mut out = Vec::new();
        for (len, candidates, ambiguous) in spec {
            let end = (start + len).min(chars.len());
            out.push(EngineSegment {
                start,
                end,
                candidates: candidates.clone(),
                ambiguous: *ambiguous,
                ambiguity_score: if *ambiguous { 1.0 } else { f32::NEG_INFINITY },
            });
            start = end;
        }
        out
    }

    fn candidates_for(&self, reading: &str) -> Vec<String> {
        self.candidates
            .get(reading)
            .cloned()
            .unwrap_or_else(|| vec![reading.to_string()])
    }

    fn learn(&self, context: &str, reading: &str, candidates: &[String], chosen: usize) {
        self.learned.lock().unwrap().push((
            context.to_string(),
            reading.to_string(),
            candidates.to_vec(),
            chosen,
        ));
    }

    fn english_word(&self, word: &str) -> Option<String> {
        self.english_words
            .as_ref()
            .and_then(|list| list.lookup(word))
            .map(str::to_string)
    }

    fn has_english_prefix(&self, prefix: &str) -> bool {
        self.english_words
            .as_ref()
            .is_some_and(|list| list.has_prefix(prefix))
    }

    fn remember_user_entry(&self, reading: &str, surface: &str) {
        self.remembered
            .lock()
            .unwrap()
            .push((reading.to_string(), surface.to_string()));
    }
}

const READY: EngineStatus = EngineStatus::Ready;

fn session() -> Session {
    Session::with_live_delay_ms(500)
}

fn send(
    session: &mut Session,
    key: KeyEvent,
    converter: &MockConverter,
    status: EngineStatus,
) -> UiUpdate {
    session.process_key(&key, Some(""), None, converter, status)
}

fn send_with_shift(
    session: &mut Session,
    key: KeyCode,
    shift: bool,
    converter: &MockConverter,
) -> UiUpdate {
    let event = KeyEvent {
        code: key,
        modifiers: Modifiers {
            shift,
            ..Modifiers::none()
        },
    };
    send(session, event, converter, READY)
}

fn type_text(
    session: &mut Session,
    text: &str,
    converter: &MockConverter,
    status: EngineStatus,
) -> UiUpdate {
    let mut last = UiUpdate::passthrough();
    for c in text.chars() {
        last = send(session, KeyEvent::ch(c), converter, status);
    }
    last
}

fn span_texts(update: &UiUpdate) -> Vec<String> {
    update.preedit.iter().map(|span| span.text.clone()).collect()
}

#[test]
fn typing_composes_the_reading_and_arms_the_live_timer() {
    let converter = MockConverter::default();
    let mut session = session();

    let update = type_text(&mut session, "kyou", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "きょう");
    assert_eq!(span_texts(&update), vec!["きょう"]);
    assert_eq!(update.preedit[0].style, PreeditStyle::Underline);
    assert_eq!(update.live_convert_after_ms, Some(500));
    assert!(update.handled);

    // An incomplete romaji syllable must not arm the timer.
    let update = send(&mut session, KeyEvent::ch('k'), &converter, READY);
    assert_eq!(span_texts(&update), vec!["きょうk"]);
    assert_eq!(update.live_convert_after_ms, None);
}

#[test]
fn a_zero_live_delay_disables_the_timer() {
    let converter = MockConverter::default();
    let mut session = Session::with_live_delay_ms(0);
    let update = type_text(&mut session, "kyou", &converter, READY);
    assert_eq!(update.live_convert_after_ms, None);
}

#[test]
fn live_conversion_then_typing_through_returns_to_composing() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string(), "京".to_string()], false)],
    );
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);

    let update = session.trigger_live_convert(Some(""), None, &converter, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);
    assert_eq!(span_texts(&update), vec!["今日"]);
    assert!(update.candidates.is_none());
    assert_eq!(update.live_convert_after_ms, None);
    assert!(update.commit_text.is_none());

    // Typing through must not commit: it returns to Composing and appends the new character.
    let update = send(&mut session, KeyEvent::ch('h'), &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "きょう");
    assert!(update.commit_text.is_none());
    assert_eq!(span_texts(&update), vec!["きょうh"]);
    assert_eq!(update.live_convert_after_ms, None);
    assert!(update.handled);
}

#[test]
fn the_right_context_reaches_the_converter() {
    let converter =
        MockConverter::with_segments("きょう", vec![(3, vec!["今日".to_string()], false)]);
    let mut session = session();
    for c in "kyou".chars() {
        session.process_key(&KeyEvent::ch(c), Some(""), Some("です。"), &converter, READY);
    }
    assert_eq!(session.right_context(), "です。");

    session.trigger_live_convert(Some(""), Some("です。"), &converter, READY);
    assert_eq!(converter.right_contexts.lock().unwrap().last().unwrap(), "です。");

    // A request without a right context clears it again (the session is already live-converted,
    // so this only refreshes the stored context).
    let calls = converter.right_contexts.lock().unwrap().len();
    session.trigger_live_convert(Some(""), None, &converter, READY);
    assert_eq!(session.right_context(), "");
    assert_eq!(converter.right_contexts.lock().unwrap().len(), calls);
}

#[test]
fn live_conversion_stays_composing_when_nothing_changed() {
    let converter = MockConverter::with_segments("あ", vec![(1, vec!["あ".to_string()], false)]);
    let mut session = session();
    type_text(&mut session, "a", &converter, READY);
    let update = session.trigger_live_convert(None, None, &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(span_texts(&update), vec!["あ"]);
    assert_eq!(update.live_convert_after_ms, None);
}

#[test]
fn live_conversion_waits_while_the_engine_loads() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyou", &converter, EngineStatus::Loading);
    let update = session.trigger_live_convert(Some(""), None, &converter, EngineStatus::Loading);
    assert_eq!(session.state(), SessionState::Composing);
    assert!(update.aux_text.is_some());
    assert_eq!(update.live_convert_after_ms, None);
}

#[test]
fn space_enters_segment_conversion_and_enter_commits_and_learns() {
    let converter = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string(), "京".to_string()], false),
            (1, vec!["は".to_string(), "葉".to_string()], false),
        ],
    );
    let mut session = session();
    type_text(&mut session, "kyouha", &converter, READY);

    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(session.focused_segment(), 0);
    assert_eq!(span_texts(&update), vec!["今日", "は"]);
    assert_eq!(update.preedit[0].style, PreeditStyle::Selected);
    assert_eq!(update.preedit[1].style, PreeditStyle::Underline);
    let candidates = update.candidates.expect("candidate window");
    assert_eq!(candidates.cursor, 0);
    assert_eq!(candidates.page_size, 9);
    assert_eq!(candidates.items.len(), 2);

    // Space cycles the candidate of the focused segment.
    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(update.candidates.as_ref().unwrap().cursor, 1);
    assert_eq!(span_texts(&update), vec!["京", "は"]);

    // Focus moves to the second segment.
    send(&mut session, KeyEvent::plain(KeyCode::Right), &converter, READY);
    assert_eq!(session.focused_segment(), 1);

    let update = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("京は"));
    assert_eq!(session.state(), SessionState::Idle);
    assert!(update.preedit.is_empty());
    assert!(update.candidates.is_none());

    let learned = converter.learned();
    assert_eq!(learned.len(), 2);
    assert_eq!(learned[0].1, "きょう");
    assert_eq!(learned[0].3, 1);
    assert_eq!(learned[1].1, "は");
    assert_eq!(learned[1].3, 0);
}

#[test]
fn shift_space_steps_back_through_candidates() {
    let converter = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string(), "京".to_string()], false),
            (1, vec!["は".to_string(), "葉".to_string()], false),
        ],
    );
    let mut session = session();
    type_text(&mut session, "kyouha", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);

    // Space moves forward ...
    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(update.candidates.as_ref().unwrap().cursor, 1);
    assert_eq!(span_texts(&update), vec!["京", "は"]);

    // ... and Shift + Space moves back without leaving segment conversion.
    let update = send_with_shift(&mut session, KeyCode::Space, true, &converter);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(session.focused_segment(), 0);
    assert_eq!(update.candidates.as_ref().unwrap().cursor, 0);
    assert_eq!(span_texts(&update), vec!["今日", "は"]);

    // Wrapping backwards from the first candidate lands on the last one, like Up.
    let update = send_with_shift(&mut session, KeyCode::Space, true, &converter);
    assert_eq!(update.candidates.as_ref().unwrap().cursor, 1);
    assert_eq!(span_texts(&update), vec!["京", "は"]);
}

#[test]
fn shift_arrows_resize_the_focused_segment() {
    let mut converter = MockConverter::with_segments(
        "きょうは",
        vec![
            (2, vec!["今日".to_string()], false),
            (2, vec!["歯".to_string()], false),
        ],
    );
    // Re-queried spans after the resize.
    converter
        .candidates
        .insert("きょう".to_string(), vec!["今日".to_string(), "京".to_string()]);
    converter
        .candidates
        .insert("よう".to_string(), vec!["用".to_string()]);
    converter
        .candidates
        .insert("う".to_string(), vec!["う".to_string()]);

    let mut session = session();
    type_text(&mut session, "kyouha", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.segments().len(), 2);
    assert_eq!((session.segments()[0].start, session.segments()[0].end), (0, 2));

    // Extend: 今日 gets one more character from the next segment.
    send_with_shift(&mut session, KeyCode::Right, true, &converter);
    assert_eq!((session.segments()[0].start, session.segments()[0].end), (0, 3));
    assert_eq!((session.segments()[1].start, session.segments()[1].end), (3, 4));
    assert_eq!(
        session.segments()[0].candidates,
        vec!["今日".to_string(), "京".to_string()]
    );

    // Extend past the end of the reading: the next segment disappears.
    send_with_shift(&mut session, KeyCode::Right, true, &converter);
    assert_eq!(session.segments().len(), 1);
    assert_eq!((session.segments()[0].start, session.segments()[0].end), (0, 4));

    // Shrink: the dropped character becomes a new segment of its own.
    send_with_shift(&mut session, KeyCode::Left, true, &converter);
    assert_eq!(session.segments().len(), 2);
    assert_eq!((session.segments()[0].start, session.segments()[0].end), (0, 3));
    assert_eq!((session.segments()[1].start, session.segments()[1].end), (3, 4));

    // Shrinking back gives the character to the following segment.
    send_with_shift(&mut session, KeyCode::Left, true, &converter);
    assert_eq!((session.segments()[0].start, session.segments()[0].end), (0, 2));
    assert_eq!((session.segments()[1].start, session.segments()[1].end), (2, 4));
    assert_eq!(session.segments().len(), 2);
}

#[test]
fn tab_jumps_between_ambiguous_segments() {
    let converter = MockConverter::with_segments(
        "きょうはい",
        vec![
            (2, vec!["今日".to_string()], false),
            (2, vec!["歯".to_string(), "葉".to_string()], true),
            (1, vec!["い".to_string()], false),
        ],
    );
    let mut session = session();
    session.set_ambiguous_focus(false);
    type_text(&mut session, "kyouhai", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.focused_segment(), 0);

    send_with_shift(&mut session, KeyCode::Tab, false, &converter);
    assert_eq!(session.focused_segment(), 1, "Tab jumps to the ambiguous word");

    // No further ambiguous segment: falls back to the next segment.
    send_with_shift(&mut session, KeyCode::Tab, false, &converter);
    assert_eq!(session.focused_segment(), 2);

    // Shift+Tab finds the ambiguous segment again.
    send_with_shift(&mut session, KeyCode::Tab, true, &converter);
    assert_eq!(session.focused_segment(), 1);
}

#[test]
fn tab_from_live_conversion_focuses_the_first_ambiguous_segment() {
    let converter = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string()], false),
            (1, vec!["は".to_string()], true),
        ],
    );
    let mut session = session();
    type_text(&mut session, "kyouha", &converter, READY);
    session.trigger_live_convert(None, None, &converter, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);

    let update = send_with_shift(&mut session, KeyCode::Tab, false, &converter);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(session.focused_segment(), 1);
    assert_eq!(update.preedit[1].style, PreeditStyle::Selected);
    assert_eq!(update.preedit[0].style, PreeditStyle::Underline);
}

#[test]
fn digit_selects_a_candidate_and_commits_a_single_segment() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string(), "京".to_string()], false)],
    );
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);

    let update = send(&mut session, KeyEvent::ch('2'), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("京"));
    assert_eq!(session.state(), SessionState::Idle);
    let learned = converter.learned();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].2, vec!["今日".to_string(), "京".to_string()]);
    assert_eq!(learned[0].3, 1);
}

#[test]
fn direct_candidate_selection_commits_the_whole_sentence() {
    let mut converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string(), "京".to_string()], false)],
    );
    converter.sentences.insert(
        "きょう".to_string(),
        vec!["今日".to_string(), "京".to_string()],
    );

    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    let update = session.select_candidate(1, Some(""), None, &converter);
    assert_eq!(update.commit_text.as_deref(), Some("京"));
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(converter.learned().len(), 1);
}

#[test]
fn typing_in_segment_mode_commits_and_starts_a_new_composition() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string()], false)],
    );
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);

    let update = send(&mut session, KeyEvent::ch('a'), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("今日"));
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "あ");
    assert_eq!(span_texts(&update), vec!["あ"]);
    assert_eq!(update.live_convert_after_ms, Some(500));
    assert_eq!(converter.learned().len(), 1);
}

#[test]
fn escape_and_backspace_leave_segment_mode_without_committing() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string()], false)],
    );
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);

    let update = send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "きょう");
    assert_eq!(span_texts(&update), vec!["きょう"]);
    assert!(update.commit_text.is_none());
    assert!(update.candidates.is_none());
    assert!(converter.learned().is_empty());
}

#[test]
fn enter_commits_the_raw_reading_without_learning() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("きょう"));
    assert_eq!(session.state(), SessionState::Idle);
    assert!(converter.learned().is_empty());
}

#[test]
fn f6_and_f7_commit_hiragana_and_katakana() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::F7), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("キョウ"));
    assert_eq!(session.state(), SessionState::Idle);

    type_text(&mut session, "kyou", &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::F6), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("きょう"));
}

#[test]
fn backspace_deletes_romaji_first_then_reading() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyo", &converter, READY);
    // "ky" + "o" already produced きょ.
    assert_eq!(session.reading(), "きょ");

    let update = send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(session.reading(), "き");
    assert_eq!(span_texts(&update), vec!["き"]);

    send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(session.reading(), "");

    // Backspace with nothing to delete is passed to the application.
    let update = send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert!(!update.handled);
}

#[test]
fn focus_out_and_reset_clear_the_input() {
    let converter = MockConverter::default();

    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    let update = session.focus_out();
    assert!(update.handled);
    assert!(update.preedit.is_empty());
    assert!(update.candidates.is_none());
    assert_eq!(update.live_convert_after_ms, None);
    assert_eq!(session.state(), SessionState::Idle);

    let mut session = self::session();
    type_text(&mut session, "kyou", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    let update = session.reset();
    assert!(update.preedit.is_empty());
    assert!(update.candidates.is_none());
    assert_eq!(session.state(), SessionState::Idle);
}

#[test]
fn command_modifiers_pass_through() {
    let converter = MockConverter::default();
    let mut session = session();

    let ctrl_k = KeyEvent {
        code: KeyCode::Char('k'),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::none()
        },
    };
    let update = send(&mut session, ctrl_k.clone(), &converter, READY);
    assert!(!update.handled);
    assert_eq!(session.state(), SessionState::Idle);

    type_text(&mut session, "kyou", &converter, READY);
    let update = send(&mut session, ctrl_k, &converter, READY);
    assert!(!update.handled);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(span_texts(&update), vec!["きょう"]);
}

#[test]
fn idle_state_passes_digits_and_navigation_through() {
    let converter = MockConverter::default();
    let mut session = session();
    for key in [
        KeyCode::Char('1'),
        KeyCode::Space,
        KeyCode::Enter,
        KeyCode::Backspace,
        KeyCode::Left,
        KeyCode::F7,
    ] {
        let update = send(&mut session, KeyEvent::plain(key.clone()), &converter, READY);
        assert!(!update.handled, "{key:?} should pass through");
        assert!(update.preedit.is_empty());
    }
    assert_eq!(session.state(), SessionState::Idle);
}

#[test]
fn shift_letter_enters_temporary_latin_mode_and_returns_to_japanese() {
    let converter = MockConverter::default();
    let mut session = session();

    // Shift+R enters LatinComposing without arming the live-conversion timer.
    let update = send_with_shift(&mut session, KeyCode::Char('R'), true, &converter);
    assert_eq!(session.state(), SessionState::LatinComposing);
    assert_eq!(span_texts(&update), vec!["R"]);
    assert_eq!(update.live_convert_after_ms, None);
    assert!(update.handled);

    // Subsequent lowercase, uppercase, digits, and symbols stay verbatim ASCII.
    for (ch, shift) in [
        ('u', false),
        ('s', false),
        ('t', false),
        ('-', false),
        ('1', false),
        ('.', false),
        ('0', false),
    ] {
        let u = send_with_shift(&mut session, KeyCode::Char(ch), shift, &converter);
        assert!(u.handled);
        assert_eq!(u.live_convert_after_ms, None);
    }
    assert_eq!(session.reading(), "Rust-1.0");

    // Enter commits verbatim and returns to Japanese mode.
    let commit = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(commit.commit_text.as_deref(), Some("Rust-1.0"));
    assert_eq!(session.state(), SessionState::Idle);

    // Next lowercase key is Japanese romaji again.
    let next = send(&mut session, KeyEvent::ch('a'), &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(span_texts(&next), vec!["あ"]);
}

#[test]
fn latin_mode_space_commits_with_trailing_space_and_f9_commits_fullwidth() {
    let converter = MockConverter::default();
    let mut session = session();

    send_with_shift(&mut session, KeyCode::Char('G'), true, &converter);
    for (ch, shift) in [
        ('i', false),
        ('t', false),
        ('H', true),
        ('u', false),
        ('b', false),
    ] {
        send_with_shift(&mut session, KeyCode::Char(ch), shift, &converter);
    }
    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("GitHub "));
    assert_eq!(session.state(), SessionState::Idle);

    // Backspace & F9 fullwidth conversion.
    send_with_shift(&mut session, KeyCode::Char('A'), true, &converter);
    send(&mut session, KeyEvent::ch('b'), &converter, READY);
    send(&mut session, KeyEvent::ch('c'), &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    let fw = send(&mut session, KeyEvent::plain(KeyCode::F9), &converter, READY);
    assert_eq!(fw.commit_text.as_deref(), Some("Ａｂ"));
    assert_eq!(session.state(), SessionState::Idle);
}

#[test]
fn shift_letter_mid_japanese_commits_japanese_and_starts_latin() {
    let converter = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string(), "京".to_string()], false),
            (4, vec!["は".to_string()], false),
        ],
    );
    let mut session = session();

    // Case 1: during Composing
    type_text(&mut session, "kyouha", &converter, READY);
    let u = send_with_shift(&mut session, KeyCode::Char('R'), true, &converter);
    assert_eq!(u.commit_text.as_deref(), Some("きょうは"));
    assert_eq!(span_texts(&u), vec!["R"]);
    assert_eq!(session.state(), SessionState::LatinComposing);
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Case 2: during LiveConverted (commits converted Japanese + learns)
    type_text(&mut session, "kyouha", &converter, READY);
    session.trigger_live_convert(Some(""), None, &converter, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);
    let u = send_with_shift(&mut session, KeyCode::Char('R'), true, &converter);
    assert_eq!(u.commit_text.as_deref(), Some("今日は"));
    assert_eq!(span_texts(&u), vec!["R"]);
    assert_eq!(session.state(), SessionState::LatinComposing);
    assert!(!converter.learned.lock().unwrap().is_empty());
}

#[test]
fn romaji_state_is_reachable_through_the_session() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "n", &converter, READY);
    assert_eq!(session.pending_romaji(), "n");
    let state = RomajiState::new();
    assert!(state.is_empty());
}

#[test]
fn enter_commits_pending_romaji_instead_of_dropping_it() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyouk", &converter, READY);
    assert_eq!(session.reading(), "きょう");
    assert_eq!(session.pending_romaji(), "k");

    let update = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("きょうk"));
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(session.pending_romaji(), "");

    // A trailing "n" still becomes ん.
    let mut session = self::session();
    type_text(&mut session, "kyoun", &converter, READY);
    assert_eq!(session.pending_romaji(), "n");
    let update = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("きょうん"));
}

#[test]
fn space_with_pending_romaji_stays_composing() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string()], false)],
    );
    let mut session = session();
    type_text(&mut session, "kyouk", &converter, READY);
    assert_eq!(session.pending_romaji(), "k");

    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.state(), SessionState::Composing, "cannot convert a partial syllable");
    assert_eq!(session.pending_romaji(), "k", "the pending syllable must not be stranded");
    assert_eq!(span_texts(&update), vec!["きょうk"]);
    assert!(update.candidates.is_none());
    assert_eq!(update.live_convert_after_ms, None);
    assert!(update.handled);
    assert!(converter.learned().is_empty());

    // Finishing the syllable makes Space convert as usual.
    let update = type_text(&mut session, "a", &converter, READY);
    assert_eq!(session.reading(), "きょうか");
    assert_eq!(update.live_convert_after_ms, Some(500));
    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert!(update.candidates.is_some());
}

#[test]
fn f6_and_f7_commit_pending_romaji_too() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyouk", &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::F6), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("きょうk"));

    type_text(&mut session, "kyouk", &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::F7), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("キョウk"));
}

/// Ten candidates: selections at index 8+ are outside the model's 8-candidate window.
fn wide_candidates() -> Vec<String> {
    (0..10).map(|index| format!("候補{index}")).collect()
}

#[test]
fn learning_is_skipped_for_selections_beyond_the_model_window() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, wide_candidates(), false)],
    );
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);

    // "9" selects index 8: it must be committed without training the learner on index 7.
    let update = send(&mut session, KeyEvent::ch('9'), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("候補8"));
    assert!(
        converter.learned().is_empty(),
        "chosen = 8 must not be clamped to 7 for learning: {:?}",
        converter.learned()
    );

    // Index 7 is inside the window and must still be learned correctly.
    let mut session = self::session();
    type_text(&mut session, "kyou", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    let update = send(&mut session, KeyEvent::ch('8'), &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("候補7"));
    let learned = converter.learned();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].2.len(), 8, "the list is truncated to the model window");
    assert_eq!(learned[0].3, 7);
}

#[test]
fn direct_selection_beyond_the_model_window_does_not_learn() {
    let mut converter = MockConverter::with_segments(
        "きょう",
        vec![(3, wide_candidates(), false)],
    );
    converter
        .sentences
        .insert("きょう".to_string(), wide_candidates());
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);

    let update = session.select_candidate(8, Some(""), None, &converter);
    assert_eq!(update.commit_text.as_deref(), Some("候補8"));
    assert_eq!(session.state(), SessionState::Idle);
    assert!(converter.learned().is_empty());

    let mut session = self::session();
    type_text(&mut session, "kyou", &converter, READY);
    let update = session.select_candidate(2, Some(""), None, &converter);
    assert_eq!(update.commit_text.as_deref(), Some("候補2"));
    let learned = converter.learned();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].3, 2);
}

#[test]
fn segment_learning_uses_the_running_sentence_context() {
    let converter = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string()], false),
            (1, vec!["は".to_string()], false),
        ],
    );
    let mut session = session();
    type_text(&mut session, "kyouha", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);

    let event = KeyEvent::plain(KeyCode::Enter);
    let update = session.process_key(&event, Some("前"), None, &converter, READY);
    assert_eq!(update.commit_text.as_deref(), Some("今日は"));

    let learned = converter.learned();
    assert_eq!(learned.len(), 2);
    assert_eq!(learned[0].0, "前", "first segment uses the surrounding context");
    assert_eq!(
        learned[1].0, "前今日",
        "later segments see the confirmed prefix of the same sentence"
    );
}

#[test]
fn auto_english_switches_to_latin_on_romaji_break_and_prefix_match() {
    let converter = MockConverter::with_english(&["cmake", "rust", "rustup", "hello", "hit", "kit"]);
    let mut session = Session::with_options(500, AutoEnglishMode::Auto);

    // "cma" breaks romaji ('c' leaks) and matches prefix "cmake" → immediate LatinComposing.
    let u = type_text(&mut session, "cmake", &converter, READY);
    assert_eq!(session.state(), SessionState::LatinComposing);
    assert_eq!(span_texts(&u), vec!["cmake"]);
    let commit = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(commit.commit_text.as_deref(), Some("cmake"));
    assert_eq!(session.state(), SessionState::Idle);

    // "rust" breaks on 's'+'t' → switches immediately, continuing "up" yields "rustup".
    let u = type_text(&mut session, "rustup", &converter, READY);
    assert_eq!(session.state(), SessionState::LatinComposing);
    assert_eq!(span_texts(&u), vec!["rustup"]);
    let commit = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(commit.commit_text.as_deref(), Some("rustup "));
    assert_eq!(session.state(), SessionState::Idle);

    // Japanese words whose prefixes are English ("hito" starts with "hit", "kitte" starts with
    // "kit") must NEVER auto-switch because romaji did not break!
    type_text(&mut session, "hito", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "ひと");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    type_text(&mut session, "kitte", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "きって");
}

#[test]
fn auto_english_promotes_pending_consonant_word_on_space_and_respects_mode() {
    let mut converter = MockConverter::with_english(&["git", "Git", "cmake", "home"]);
    converter
        .candidates
        .insert("ほめ".to_string(), vec!["褒め".to_string()]);

    // "git" has pending 't' (could still become ぎたー), so typing stays Composing,
    // and pressing Space promotes it to English candidates.
    let mut session = Session::with_options(500, AutoEnglishMode::Auto);
    type_text(&mut session, "git", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    let u = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(span_texts(&u), vec!["git"]);
    let commit = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(commit.commit_text.as_deref(), Some("git"));

    // Pure-hiragana 4-char word ("home" = ほめ) keeps Japanese top-1, adds "home" as candidate.
    type_text(&mut session, "home", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    let u = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    let cands: Vec<String> = u
        .candidates
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.surface)
        .collect();
    assert_eq!(cands[0], "褒め");
    assert!(cands.contains(&"home".to_string()));
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Candidates mode keeps Composing on "cmake" and surfaces "cmake" first on Space.
    let mut cand_session = Session::with_options(500, AutoEnglishMode::Candidates);
    type_text(&mut cand_session, "cmake", &converter, READY);
    assert_eq!(cand_session.state(), SessionState::Composing);
    let u = send(&mut cand_session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(span_texts(&u), vec!["cmake"]);

    // Off mode never auto-switches and does not promote "git" on Space.
    let mut off_session = Session::with_options(500, AutoEnglishMode::Off);
    type_text(&mut off_session, "cmake", &converter, READY);
    assert_eq!(off_session.state(), SessionState::Composing);
    // F10 still commits raw ASCII verbatim.
    let f10 = send(&mut off_session, KeyEvent::plain(KeyCode::F10), &converter, READY);
    assert_eq!(f10.commit_text.as_deref(), Some("cmake"));
}

#[test]
fn auto_english_returns_to_japanese_when_kana_follows_word() {
    let converter = MockConverter::with_english(&[
        "rust", "rustup", "cmake", "git", "linux", "poke", "nayuta", "hit", "kit", "ten",
    ]);
    let mut session = Session::with_options(500, AutoEnglishMode::Auto);

    // "rustnobenkyouhou" → auto-switches to Latin on "rust", then commits "rust" on "no" and
    // resumes Japanese composing for "のべんきょうほう".
    let mut committed = Vec::new();
    for ch in "rustnobenkyouhou".chars() {
        let u = send(&mut session, KeyEvent::ch(ch), &converter, READY);
        if let Some(c) = u.commit_text {
            committed.push(c);
        }
    }
    assert_eq!(committed, vec!["rust"]);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "のべんきょうほう");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Pending-consonant words followed by a particle ("gitno", "linuxno") also split cleanly.
    for (input, expected_en, expected_ja) in [
        ("cmakede", "cmake", "で"),
        ("gitno", "git", "の"),
        ("linuxno", "linux", "の"),
        ("rusttte", "rust", "って"),
        ("rustkyou", "rust", "きょう"),
        ("rustaru", "rust", "ある"),
    ] {
        let mut commits = Vec::new();
        for ch in input.chars() {
            let u = send(&mut session, KeyEvent::ch(ch), &converter, READY);
            if let Some(c) = u.commit_text {
                commits.push(c);
            }
        }
        assert_eq!(commits, vec![expected_en], "input={input}");
        assert_eq!(session.state(), SessionState::Composing, "input={input}");
        assert_eq!(session.reading(), expected_ja, "input={input}");
        send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);
    }

    // Valid Japanese words starting with English prefixes still never switch to Latin.
    for (input, expected_ja) in [("gitaa", "ぎたあ"), ("tenki", "てんき"), ("kitte", "きって")] {
        type_text(&mut session, input, &converter, READY);
        assert_eq!(session.state(), SessionState::Composing, "input={input}");
        assert_eq!(session.reading(), expected_ja, "input={input}");
        send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);
    }
}

#[test]
fn auto_return_does_not_split_explicit_shift_latin_inflections_or_identifiers() {
    let converter = MockConverter::with_english(&["rust", "rustup", "poke", "nayuta"]);
    let mut session = Session::with_options(500, AutoEnglishMode::Auto);

    // Explicit Shift+Letter enters non-auto Latin mode: proper nouns like "Pokemon" never split.
    send_with_shift(&mut session, KeyCode::Char('P'), true, &converter);
    let mut commits = Vec::new();
    for ch in "okemon".chars() {
        let u = send(&mut session, KeyEvent::ch(ch), &converter, READY);
        if let Some(c) = u.commit_text {
            commits.push(c);
        }
    }
    assert!(commits.is_empty());
    assert_eq!(session.state(), SessionState::LatinComposing);
    assert_eq!(session.reading(), "Pokemon");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // English continuations, inflections, and code identifiers stay in LatinComposing.
    for token in ["rustup", "rusted", "rusting", "rusty", "rust_no", "rust-no"] {
        let mut commits = Vec::new();
        for ch in token.chars() {
            let u = send(&mut session, KeyEvent::ch(ch), &converter, READY);
            if let Some(c) = u.commit_text {
                commits.push(c);
            }
        }
        assert!(commits.is_empty(), "token={token} should not split");
        assert_eq!(session.state(), SessionState::LatinComposing, "token={token}");
        assert_eq!(session.reading(), token, "token={token}");
        send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);
    }

    // Mid-word Shift switches off auto-return so CamelCase stays intact.
    type_text(&mut session, "rust", &converter, READY);
    assert_eq!(session.state(), SessionState::LatinComposing);
    send_with_shift(&mut session, KeyCode::Char('H'), true, &converter);
    type_text(&mut session, "ubno", &converter, READY);
    assert_eq!(session.state(), SessionState::LatinComposing);
    assert_eq!(session.reading(), "rustHubno");
}

#[test]
fn backspace_reabsorbs_leaked_romaji_consonant_for_continuation() {
    let converter = MockConverter::default();
    let mut session = session();

    // Exact repro: "taipk" -> Backspace -> "ingu" => "たいぴんぐ" (not "たいpいんぐ").
    type_text(&mut session, "taipk", &converter, READY);
    assert_eq!(session.reading(), "たいp");
    assert_eq!(session.pending_romaji(), "k");
    let u = send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(span_texts(&u), vec!["たいp"]);
    assert_eq!(session.reading(), "たい");
    assert_eq!(session.pending_romaji(), "p");
    type_text(&mut session, "ingu", &converter, READY);
    assert_eq!(session.reading(), "たいぴんぐ");
    assert_eq!(session.pending_romaji(), "");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Multi-char leaked prefix ("taishk" -> Backspace -> "i" => "たいし").
    type_text(&mut session, "taishk", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(session.reading(), "たい");
    assert_eq!(session.pending_romaji(), "sh");
    type_text(&mut session, "i", &converter, READY);
    assert_eq!(session.reading(), "たいし");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Non-prefix leaked char deleted from reading ("taipq" -> Backspace -> "ingu" => "たいぴんぐ").
    type_text(&mut session, "taipq", &converter, READY);
    assert_eq!(session.pending_romaji(), "");
    send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(session.reading(), "たい");
    assert_eq!(session.pending_romaji(), "p");
    type_text(&mut session, "ingu", &converter, READY);
    assert_eq!(session.reading(), "たいぴんぐ");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Chained typos ("taipkz" -> 2x Backspace -> "ingu" => "たいぴんぐ").
    type_text(&mut session, "taipkz", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    type_text(&mut session, "ingu", &converter, READY);
    assert_eq!(session.reading(), "たいぴんぐ");
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Deleting the sole pending consonant returns cleanly to Idle.
    type_text(&mut session, "p", &converter, READY);
    let u = send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert!(u.handled);
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(session.reading(), "");
    assert_eq!(session.pending_romaji(), "");
}

#[test]
fn escape_and_shift_enter_let_user_commit_hiragana_after_live_conversion() {
    let converter = MockConverter::with_segments(
        "きょう",
        vec![(3, vec!["今日".to_string(), "きょう".to_string()], false)],
    );
    let mut session = session();

    // Esc cancels live conversion back to hiragana WITHOUT re-arming the live timer.
    type_text(&mut session, "kyou", &converter, READY);
    session.trigger_live_convert(Some(""), None, &converter, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);
    let canceled = send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(span_texts(&canceled), vec!["きょう"]);
    assert_eq!(canceled.live_convert_after_ms, None);
    let commit = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(commit.commit_text.as_deref(), Some("きょう"));
    assert!(converter.learned().is_empty());

    // Muhenkan also cancels live conversion without re-arming the live timer.
    type_text(&mut session, "kyou", &converter, READY);
    session.trigger_live_convert(Some(""), None, &converter, READY);
    let muhenkan = send(&mut session, KeyEvent::plain(KeyCode::Muhenkan), &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(span_texts(&muhenkan), vec!["きょう"]);
    assert_eq!(muhenkan.live_convert_after_ms, None);
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // Shift+Enter commits hiragana in one keystroke even from LiveConverted.
    type_text(&mut session, "kyou", &converter, READY);
    session.trigger_live_convert(Some(""), None, &converter, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);
    let direct = send_with_shift(&mut session, KeyCode::Enter, true, &converter);
    assert_eq!(direct.commit_text.as_deref(), Some("きょう"));
    assert_eq!(session.state(), SessionState::Idle);
    assert!(converter.learned().is_empty());
}

// ---------------------------------------------------------------- input mode

#[test]
fn alphanumeric_mode_passes_every_key_through() {
    let converter = MockConverter::default();
    let mut session = session();

    let switched = session.set_input_mode(InputMode::Alphanumeric);
    assert_eq!(session.input_mode(), InputMode::Alphanumeric);
    assert_eq!(switched.mode, Some(InputMode::Alphanumeric));
    assert!(switched.handled);
    assert!(switched.preedit.is_empty());

    // `k` would normally start か; in direct input it belongs to the application.
    let passed = send(&mut session, KeyEvent::ch('k'), &converter, READY);
    assert!(!passed.handled);
    assert!(passed.preedit.is_empty());
    assert!(passed.commit_text.is_none());
    assert_eq!(session.state(), SessionState::Idle);

    // Space and Enter are the application's too, and nothing is composed.
    assert!(!send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY).handled);
    assert_eq!(session.reading(), "");

    // Back to Japanese: typing composes again.
    let back = session.toggle_input_mode();
    assert_eq!(back.mode, Some(InputMode::Hiragana));
    let update = type_text(&mut session, "kyou", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(span_texts(&update), vec!["きょう"]);
}

#[test]
fn switching_mode_mid_composition_commits_instead_of_dropping_the_preedit() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);
    assert_eq!(session.state(), SessionState::Composing);

    let switched = session.set_input_mode(InputMode::Alphanumeric);
    // MS-IME behaviour: the pending reading is committed, then the mode changes.
    assert_eq!(switched.commit_text.as_deref(), Some("きょう"));
    assert!(switched.preedit.is_empty());
    assert!(switched.handled);
    assert_eq!(switched.mode, Some(InputMode::Alphanumeric));
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(session.reading(), "");
}

#[test]
fn switching_to_the_current_mode_is_a_no_op() {
    let converter = MockConverter::default();
    let mut session = session();
    type_text(&mut session, "kyou", &converter, READY);

    let same = session.set_input_mode(InputMode::Hiragana);
    // Nothing is committed and the preedit survives.
    assert!(same.commit_text.is_none());
    assert_eq!(span_texts(&same), vec!["きょう"]);
    assert_eq!(session.state(), SessionState::Composing);
    assert_eq!(session.reading(), "きょう");
}

#[test]
fn toggling_from_idle_reports_the_new_mode_without_committing() {
    let mut session = session();
    let update = session.toggle_input_mode();
    assert_eq!(update.mode, Some(InputMode::Alphanumeric));
    assert!(update.commit_text.is_none());
    assert!(update.handled);

    let again = session.toggle_input_mode();
    assert_eq!(again.mode, Some(InputMode::Hiragana));
}

#[test]
fn space_focuses_the_first_ambiguous_segment_by_default() {
    let converter = MockConverter::with_segments(
        "きょうはい",
        vec![
            (2, vec!["今日".to_string()], false),
            (2, vec!["歯".to_string(), "葉".to_string()], true),
            (1, vec!["い".to_string()], false),
        ],
    );
    let mut session = session();
    assert!(session.ambiguous_focus());

    // Composing -> Space focuses segment 1 (ambiguous) and opens its candidates.
    type_text(&mut session, "kyouhai", &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(session.focused_segment(), 1);
    assert_eq!(update.preedit[1].style, PreeditStyle::Selected);
    let cands = update.candidates.expect("candidates");
    assert_eq!(
        cands.items.iter().map(|i| i.surface.as_str()).collect::<Vec<_>>(),
        vec!["歯", "葉"]
    );
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &converter, READY);

    // LiveConverted -> Space / Down also focuses segment 1.
    type_text(&mut session, "kyouhai", &converter, READY);
    session.trigger_live_convert(None, None, &converter, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::Down), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(session.focused_segment(), 1);
    assert_eq!(update.preedit[1].style, PreeditStyle::Selected);

    // When no segment crosses the ambiguous flag, focus goes to the highest ambiguity_score.
    let scored = MockConverter::with_scored_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string()], false, 0.05),
            (1, vec!["は".to_string(), "歯".to_string()], false, 0.22),
        ],
    );
    let mut session = self::session();
    type_text(&mut session, "kyouha", &scored, READY);
    let update = send(&mut session, KeyEvent::plain(KeyCode::Space), &scored, READY);
    assert_eq!(session.focused_segment(), 1);
    assert_eq!(update.preedit[1].style, PreeditStyle::Selected);
}

#[test]
fn digit_selection_advances_across_ambiguous_segments_and_commits() {
    let converter = MockConverter::with_segments(
        "きょうはのひ",
        vec![
            (3, vec!["今日".to_string()], false),
            (1, vec!["歯".to_string(), "葉".to_string()], true),
            (1, vec!["の".to_string()], false),
            (1, vec!["日".to_string(), "火".to_string()], true),
        ],
    );
    let mut session = session();
    type_text(&mut session, "kyouhanohi", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.focused_segment(), 1);

    // Selecting candidate 2 on segment 1 skips non-ambiguous segment 2 and moves to 3.
    let mid = send(&mut session, KeyEvent::ch('2'), &converter, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(session.focused_segment(), 3);
    assert_eq!(mid.preedit[3].style, PreeditStyle::Selected);

    // Selecting candidate 1 on the last ambiguous segment commits the sentence.
    let done = send(&mut session, KeyEvent::ch('1'), &converter, READY);
    assert_eq!(done.commit_text.as_deref(), Some("今日葉の日"));
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(converter.learned().len(), 4);
}

#[test]
fn live_ambiguous_candidates_shows_candidates_only_when_ambiguous() {
    let confident = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string()], false),
            (1, vec!["は".to_string()], false),
        ],
    );
    let mut session = session();
    session.set_live_ambiguous_candidates(true);
    type_text(&mut session, "kyouha", &confident, READY);
    let live = session.trigger_live_convert(Some(""), None, &confident, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);
    assert!(live.candidates.is_none());
    // Digits still commit normally when no live candidate window is shown.
    let digit_commit = send(&mut session, KeyEvent::ch('2'), &confident, READY);
    assert_eq!(digit_commit.commit_text.as_deref(), Some("今日は2"));

    // Now with an ambiguous segment: live conversion opens candidates on the ambiguous segment.
    let ambiguous = MockConverter::with_segments(
        "きょうは",
        vec![
            (3, vec!["今日".to_string()], false),
            (1, vec!["歯".to_string(), "葉".to_string()], true),
        ],
    );
    type_text(&mut session, "kyouha", &ambiguous, READY);
    let live = session.trigger_live_convert(Some(""), None, &ambiguous, READY);
    assert_eq!(session.state(), SessionState::LiveConverted);
    assert_eq!(session.focused_segment(), 1);
    assert_eq!(live.preedit[0].style, PreeditStyle::Underline);
    assert_eq!(live.preedit[1].style, PreeditStyle::Selected);
    let cands = live.candidates.expect("live candidates for ambiguous segment");
    assert_eq!(cands.cursor, 0);
    assert_eq!(
        cands.items.iter().map(|i| i.surface.as_str()).collect::<Vec<_>>(),
        vec!["歯", "葉"]
    );

    // Continued typing returns to Composing and dismisses the live candidate window.
    let typed = send(&mut session, KeyEvent::ch('k'), &ambiguous, READY);
    assert_eq!(session.state(), SessionState::Composing);
    assert!(typed.candidates.is_none());
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &ambiguous, READY);

    // Down / Space immediately cycles to the next candidate since the list is already open.
    type_text(&mut session, "kyouha", &ambiguous, READY);
    session.trigger_live_convert(Some(""), None, &ambiguous, READY);
    let cycled = send(&mut session, KeyEvent::plain(KeyCode::Down), &ambiguous, READY);
    assert_eq!(session.state(), SessionState::SegmentConverting);
    assert_eq!(cycled.candidates.as_ref().unwrap().cursor, 1);
    assert_eq!(span_texts(&cycled), vec!["今日", "葉"]);
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &ambiguous, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Escape), &ambiguous, READY);

    // Clicking or pressing digit 2 selects the candidate directly on the ambiguous segment.
    type_text(&mut session, "kyouha", &ambiguous, READY);
    session.trigger_live_convert(Some(""), None, &ambiguous, READY);
    let picked = session.select_candidate(1, Some(""), None, &ambiguous);
    assert_eq!(picked.commit_text.as_deref(), Some("今日葉"));
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(ambiguous.learned().len(), 2);
}

#[test]
fn auto_user_dict_remembers_only_manually_edited_segments() {
    let converter = MockConverter::with_segments(
        "あらいさん",
        vec![
            (3, vec!["新井".to_string(), "アライ".to_string()], true),
            (2, vec!["さん".to_string(), "三".to_string()], false),
        ],
    );
    let mut session = session();

    // Committing directly without changing any candidate does not write to user_dict.
    type_text(&mut session, "araisan", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    let plain = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(plain.commit_text.as_deref(), Some("新井さん"));
    assert!(converter.remembered().is_empty());

    // Cycling segment 0 to "アライ" and committing remembers only ("あらい", "アライ").
    type_text(&mut session, "araisan", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    let edited = send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(edited.commit_text.as_deref(), Some("アライさん"));
    assert_eq!(
        converter.remembered(),
        vec![("あらい".to_string(), "アライ".to_string())]
    );

    // Disabling auto_user_dict stops recording manual edits.
    session.set_auto_user_dict(false);
    type_text(&mut session, "araisan", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Enter), &converter, READY);
    assert_eq!(converter.remembered().len(), 1);
}

#[test]
fn resizing_segment_resplits_remaining_tail_with_prefix_context() {
    let mut converter = MockConverter::with_segments(
        "きょうはあめ",
        vec![
            (3, vec!["今日".to_string()], false),
            (3, vec!["はあめ".to_string()], false),
        ],
    );
    converter
        .candidates
        .insert("きょ".to_string(), vec!["虚".to_string()]);
    converter.segmentations.insert(
        "うはあめ".to_string(),
        vec![
            (2, vec!["うは".to_string()], false),
            (2, vec!["雨".to_string(), "飴".to_string()], true),
        ],
    );

    let mut session = session();
    type_text(&mut session, "kyouhaame", &converter, READY);
    send(&mut session, KeyEvent::plain(KeyCode::Space), &converter, READY);
    assert_eq!(session.segments().len(), 2);

    // Shrinking segment 0 ("きょう" -> "きょ") re-splits the remaining "うはあめ" into two segments.
    let update = send_with_shift(&mut session, KeyCode::Left, true, &converter);
    assert_eq!(session.segments().len(), 3);
    assert_eq!((session.segments()[0].start, session.segments()[0].end), (0, 2));
    assert_eq!((session.segments()[1].start, session.segments()[1].end), (2, 4));
    assert_eq!((session.segments()[2].start, session.segments()[2].end), (4, 6));
    assert_eq!(span_texts(&update), vec!["虚", "うは", "雨"]);
    assert!(session.segments()[2].ambiguous);
}

#[test]
fn composing_cursor_moves_and_edits_in_the_middle() {
    let converter = MockConverter::default();
    let mut session = session();

    type_text(&mut session, "kyouha", &converter, READY);
    assert_eq!(session.reading(), "きょうは");
    assert_eq!(session.composing_cursor(), 4);

    // Move cursor left twice to position 2 ("きょ|うは").
    let u = send(&mut session, KeyEvent::plain(KeyCode::Left), &converter, READY);
    assert_eq!(u.preedit_cursor, Some(3));
    assert_eq!(u.live_convert_after_ms, None);
    let u = send(&mut session, KeyEvent::plain(KeyCode::Left), &converter, READY);
    assert_eq!(session.composing_cursor(), 2);
    assert_eq!(u.preedit_cursor, Some(2));
    assert_eq!(u.live_convert_after_ms, None);

    // Insert "な" at position 2 ("きょな|うは").
    let u = type_text(&mut session, "na", &converter, READY);
    assert_eq!(session.reading(), "きょなうは");
    assert_eq!(session.composing_cursor(), 3);
    assert_eq!(u.preedit_cursor, Some(3));
    assert_eq!(u.live_convert_after_ms, None);

    // Pending "n" displays as "n" at the cursor ("きょなn|うは").
    let u = send(&mut session, KeyEvent::ch('n'), &converter, READY);
    assert_eq!(span_texts(&u), vec!["きょなnうは"]);
    assert_eq!(u.preedit_cursor, Some(4));

    // First Backspace removes pending "n", second removes "な".
    let u = send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(span_texts(&u), vec!["きょなうは"]);
    assert_eq!(u.preedit_cursor, Some(3));
    let u = send(&mut session, KeyEvent::plain(KeyCode::Backspace), &converter, READY);
    assert_eq!(session.reading(), "きょうは");
    assert_eq!(session.composing_cursor(), 2);
    assert_eq!(u.preedit_cursor, Some(2));

    // Delete removes the character after the cursor ("う").
    let u = send(&mut session, KeyEvent::plain(KeyCode::Delete), &converter, READY);
    assert_eq!(session.reading(), "きょは");
    assert_eq!(session.composing_cursor(), 2);
    assert_eq!(u.preedit_cursor, Some(2));

    // Home / End move to 0 and end of reading.
    let u = send(&mut session, KeyEvent::plain(KeyCode::Home), &converter, READY);
    assert_eq!(session.composing_cursor(), 0);
    assert_eq!(u.preedit_cursor, Some(0));
    let u = send(&mut session, KeyEvent::plain(KeyCode::End), &converter, READY);
    assert_eq!(session.composing_cursor(), 3);
    assert_eq!(u.preedit_cursor, None);
}
