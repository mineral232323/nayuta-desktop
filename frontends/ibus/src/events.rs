//! The engine's outward UI events, independent of D-Bus.
//!
//! The handler only pushes [`EngineEvent`]s into an [`EventSink`]. The real sink turns them into
//! `org.freedesktop.IBus.Engine` signals; tests use [`RecordingSink`] and inspect the events
//! directly, so the whole update logic is testable without an `ibus-daemon`.

use crate::types::{IBusLookupTable, IBusText};

/// One signal the engine must emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// `CommitText(IBusText)`.
    CommitText(IBusText),
    /// `ShowPreeditText()`.
    ShowPreeditText,
    /// `UpdatePreeditText(IBusText, cursor_pos, visible)`.
    UpdatePreeditText {
        text: IBusText,
        cursor_pos: u32,
        visible: bool,
    },
    /// `HidePreeditText()`.
    HidePreeditText,
    /// `UpdateAuxiliaryText(IBusText, visible)`.
    UpdateAuxiliaryText { text: IBusText, visible: bool },
    /// `HideAuxiliaryText()`.
    HideAuxiliaryText,
    /// `UpdateLookupTable(IBusLookupTable, visible)`.
    UpdateLookupTable {
        table: IBusLookupTable,
        visible: bool,
    },
    /// `HideLookupTable()`.
    HideLookupTable,
}

/// Destination of [`EngineEvent`]s.
pub trait EventSink {
    /// Records one event.
    fn emit(&mut self, event: EngineEvent);
}

/// Sink that keeps the events in order.
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Vec<EngineEvent>,
}

impl RecordingSink {
    /// An empty sink.
    pub fn new() -> Self {
        RecordingSink::default()
    }

    /// Removes and returns every recorded event.
    pub fn take(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.events)
    }

    /// Recorded events, oldest first.
    pub fn events(&self) -> &[EngineEvent] {
        &self.events
    }
}

impl EventSink for RecordingSink {
    fn emit(&mut self, event: EngineEvent) {
        self.events.push(event);
    }
}

/// Sink that drops its events (useful when no D-Bus connection is available).
#[derive(Debug, Default)]
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&mut self, _event: EngineEvent) {}
}
