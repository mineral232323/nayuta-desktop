//! TSF edit sessions: reading the surrounding context and rendering daemon updates.
//!
//! TSF only lets a text service touch a document inside a `DoEditSession` callback requested with
//! `ITfContext::RequestEditSession`. Two sessions cover everything the service needs:
//!
//! * [`ReadContextSession`] runs read-only and returns the text before the composition, which the
//!   daemon uses for context-aware conversion.
//! * [`RenderEditSession`] runs read/write and turns a [`UiUpdate`] into an actual commit, preedit,
//!   per-span display attributes and caret position.

use std::cell::RefCell;
use std::rc::Rc;

use nayuta_proto::{PreeditStyle, UiUpdate};
use windows::core::{implement, Error, Interface, Result};
use windows::Win32::Foundation::{E_FAIL, FALSE, RECT};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfContext, ITfContextComposition, ITfEditSession,
    ITfContextView, ITfEditSession_Impl, ITfInsertAtSelection, ITfRange, GUID_PROP_ATTRIBUTE,
    INSERT_TEXT_AT_SELECTION_FLAGS, TF_AE_END, TF_ANCHOR_END, TF_ANCHOR_START,
    TF_DEFAULT_SELECTION, TF_SELECTION, TF_SELECTIONSTYLE,
};

use crate::text::{self, to_utf16};

/// Number of UTF-16 code units read before the caret as surrounding context.
const CONTEXT_UNITS: i32 = text::MAX_SURROUNDING_CHARS as i32;

/// Number of UTF-16 code units read after the caret as the refiner's right context.
const RIGHT_CONTEXT_UNITS: i32 = text::MAX_RIGHT_CONTEXT_CHARS as i32;

/// Shared slot an edit session writes its result into, read by the caller right after
/// `RequestEditSession` returned.
pub type Slot<T> = Rc<RefCell<Option<T>>>;

/// Creates an empty [`Slot`].
pub fn slot<T>() -> Slot<T> {
    Rc::new(RefCell::new(None))
}

/// Reads the slot, leaving it empty.
pub fn take_slot<T>(slot: &Slot<T>) -> Option<T> {
    slot.borrow_mut().take()
}

/// `TfGuidAtom` of each preedit display attribute, resolved once on activation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayAtoms {
    pub input: u32,
    pub selected: u32,
    pub ambiguous: u32,
}

impl DisplayAtoms {
    /// Atom for a span style; `Plain` spans carry no attribute.
    pub fn atom(self, style: PreeditStyle) -> Option<u32> {
        let atom = match style {
            PreeditStyle::Plain => return None,
            PreeditStyle::Underline => self.input,
            PreeditStyle::Selected => self.selected,
            PreeditStyle::Ambiguous => self.ambiguous,
        };
        (atom != 0).then_some(atom)
    }
}

fn selection_range(context: &ITfContext, ec: u32) -> Result<ITfRange> {
    let mut selection = [TF_SELECTION::default()];
    let mut fetched = 0u32;
    unsafe { context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selection, &mut fetched)? };
    if fetched == 0 {
        return Err(Error::from_hresult(E_FAIL));
    }
    let range = unsafe { std::mem::ManuallyDrop::take(&mut selection[0].range) };
    range.ok_or_else(|| Error::from_hresult(E_FAIL))
}

/// Copy of `range` collapsed to its start, at the beginning of the preedit text.
///
/// Covers everything that grows a range forwards or shifts it backwards: the composition start is
/// offset `0` for per-span display attributes, and the surrounding-context read goes left from it.
fn collapsed_start(ec: u32, range: &ITfRange) -> Result<ITfRange> {
    let range = unsafe { range.Clone() }?;
    unsafe { range.Collapse(ec, TF_ANCHOR_START)? };
    Ok(range)
}

/// Copy of `range` collapsed to its end: the caret position after committed text.
fn collapsed_end(ec: u32, range: &ITfRange) -> Result<ITfRange> {
    let range = unsafe { range.Clone() }?;
    unsafe { range.Collapse(ec, TF_ANCHOR_END)? };
    Ok(range)
}

/// Shifts a range collapsed at offset `0` to `[start, end)`, widening the end first.
///
/// `ShiftStart` moves `end` along with `start` when `end < start`, so growing the range has to go
/// end-first: `ShiftEnd(ec, end)` is measured from the collapsed start, then `ShiftStart(ec, start)`
/// keeps the already-widened end.
fn shift_forward(ec: u32, range: &ITfRange, start: i32, end: i32) -> Result<()> {
    let mut shifted = 0i32;
    unsafe {
        range.ShiftEnd(ec, end, &mut shifted, std::ptr::null())?;
        range.ShiftStart(ec, start, &mut shifted, std::ptr::null())?;
    }
    Ok(())
}

/// Shifts a range collapsed at offset `0` backwards (negative `start`), keeping the end fixed.
fn shift_backward(ec: u32, range: &ITfRange, start: i32, end: i32) -> Result<()> {
    let mut shifted = 0i32;
    unsafe {
        range.ShiftStart(ec, start, &mut shifted, std::ptr::null())?;
        range.ShiftEnd(ec, end, &mut shifted, std::ptr::null())?;
    }
    Ok(())
}

fn select(ec: u32, context: &ITfContext, range: &ITfRange) -> Result<()> {
    let mut selection = [TF_SELECTION {
        range: std::mem::ManuallyDrop::new(Some(unsafe { range.Clone() }?)),
        style: TF_SELECTIONSTYLE {
            ase: TF_AE_END,
            fInterimChar: FALSE,
        },
    }];
    let result = unsafe { context.SetSelection(ec, &selection) };
    // `SetSelection` added its own reference to the range; drop the one this array owns. Leaving it
    // in `ManuallyDrop` would leak an `ITfRange` on every keystroke.
    unsafe { std::mem::ManuallyDrop::drop(&mut selection[0].range) };
    result
}

/// Screen rectangle of `range`, if TSF can measure it.
fn text_ext(view: &ITfContextView, ec: u32, range: &ITfRange) -> Option<RECT> {
    let mut rect = RECT::default();
    let mut clipped = FALSE;
    if unsafe { view.GetTextExt(ec, range, &mut rect, &mut clipped) }.is_err() {
        return None;
    }
    // A collapsed caret legitimately has zero width; only the height carries meaning.
    (rect.bottom > rect.top && rect.right >= rect.left).then_some(rect)
}

fn clear_attribute(ec: u32, context: &ITfContext, range: &ITfRange) {
    if let Ok(property) = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE) } {
        let _ = unsafe { property.Clear(ec, range) };
    }
}

fn end_composition(ec: u32, context: &ITfContext, composition: &ITfComposition) -> Result<()> {
    if let Ok(range) = unsafe { composition.GetRange() } {
        clear_attribute(ec, context, &range);
        if let Ok(caret) = collapsed_end(ec, &range) {
            let _ = select(ec, context, &caret);
        }
    }
    unsafe { composition.EndComposition(ec) }
}

fn insert_at_selection(ec: u32, context: &ITfContext, utf16: &[u16]) -> Result<()> {
    if let Ok(insert) = context.cast::<ITfInsertAtSelection>() {
        let range =
            unsafe { insert.InsertTextAtSelection(ec, INSERT_TEXT_AT_SELECTION_FLAGS(0), utf16) }?;
        let caret = collapsed_end(ec, &range)?;
        return select(ec, context, &caret);
    }
    // Fallback for documents without `ITfInsertAtSelection`.
    let range = selection_range(context, ec)?;
    unsafe { range.SetText(ec, 0, utf16)? };
    let caret = collapsed_end(ec, &range)?;
    select(ec, context, &caret)
}

/// Read-only session returning the text before the composition (or before the selection).
#[derive(Debug)]
#[implement(ITfEditSession)]
pub struct ReadContextSession {
    context: ITfContext,
    composition: Option<ITfRange>,
    out: Slot<(String, String)>,
}

impl ReadContextSession {
    /// Session reading up to 64 code units before `composition` (or the current selection) and
    /// up to 32 code units after it, as `(before, after)`.
    pub fn new(context: &ITfContext, composition: Option<&ITfRange>) -> (Self, Slot<(String, String)>) {
        let out = slot();
        (
            ReadContextSession {
                context: context.clone(),
                composition: composition.cloned(),
                out: out.clone(),
            },
            out,
        )
    }
}

impl ITfEditSession_Impl for ReadContextSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let anchor = match &self.composition {
            Some(range) => collapsed_start(ec, range)?,
            None => collapsed_start(ec, &selection_range(&self.context, ec)?)?,
        };
        let mut units = vec![0u16; CONTEXT_UNITS as usize];
        let mut count = 0u32;
        shift_backward(ec, &anchor, -CONTEXT_UNITS, 0)?;
        unsafe { anchor.GetText(ec, 0, &mut units, &mut count)? };
        let count = (count as usize).min(units.len());
        let before = text::surrounding_from_utf16(&units[..count]);

        // Mirror the read to the right of the caret for the stage-2 right context. A host that
        // refuses the forward range simply yields no right context, which the daemon treats as
        // "sentence end".
        let after = match collapsed_end(ec, &anchor) {
            Ok(end_anchor) => {
                let mut right_units = vec![0u16; RIGHT_CONTEXT_UNITS as usize];
                let mut right_count = 0u32;
                match shift_forward(ec, &end_anchor, 0, RIGHT_CONTEXT_UNITS)
                    .and_then(|()| unsafe { end_anchor.GetText(ec, 0, &mut right_units, &mut right_count) })
                {
                    Ok(()) => {
                        let right_count = (right_count as usize).min(right_units.len());
                        text::right_context_from_utf16(&right_units[..right_count])
                    }
                    Err(error) => {
                        tracing::debug!(?error, "right-context read failed");
                        String::new()
                    }
                }
            }
            Err(error) => {
                tracing::debug!(?error, "right-context anchor failed");
                String::new()
            }
        };
        *self.out.borrow_mut() = Some((before, after));
        Ok(())
    }
}

/// Read/write session applying one daemon [`UiUpdate`] to the document.
#[derive(Debug)]
#[implement(ITfEditSession)]
pub struct RenderEditSession {
    context: ITfContext,
    sink: Option<ITfCompositionSink>,
    composition: Option<ITfComposition>,
    update: UiUpdate,
    atoms: DisplayAtoms,
    composition_out: Slot<ITfComposition>,
    caret_out: Slot<RECT>,
}

impl RenderEditSession {
    /// Session applying `update`; the resulting active composition lands in the returned slot, and
    /// the screen caret rectangle (for candidate placement) in the other.
    pub fn new(
        context: &ITfContext,
        sink: Option<&ITfCompositionSink>,
        composition: Option<&ITfComposition>,
        update: UiUpdate,
        atoms: DisplayAtoms,
    ) -> (Self, Slot<ITfComposition>, Slot<RECT>) {
        let composition_out = slot();
        let caret_out = slot();
        (
            RenderEditSession {
                context: context.clone(),
                sink: sink.cloned(),
                composition: composition.cloned(),
                update,
                atoms,
                composition_out: composition_out.clone(),
                caret_out: caret_out.clone(),
            },
            composition_out,
            caret_out,
        )
    }

    /// Writes `commit` into the active composition and ends it.
    fn commit_into_composition(
        &self,
        ec: u32,
        commit: &str,
        composition: &ITfComposition,
    ) -> Result<()> {
        let range = unsafe { composition.GetRange() }?;
        unsafe { range.SetText(ec, 0, &to_utf16(commit))? };
        clear_attribute(ec, &self.context, &range);
        end_composition(ec, &self.context, composition)
    }

    fn clear_preedit(&self, ec: u32, composition: Option<&ITfComposition>) -> Result<()> {
        let Some(composition) = composition else {
            return Ok(());
        };
        let range = unsafe { composition.GetRange() }?;
        unsafe { range.SetText(ec, 0, &[])? };
        clear_attribute(ec, &self.context, &range);
        end_composition(ec, &self.context, composition)
    }

    fn render_preedit(&self, ec: u32, composition: Option<&ITfComposition>) -> Result<()> {
        let flat = text::flatten_preedit_with_cursor(
            &self.update.preedit,
            self.update.preedit_cursor,
        );
        let composition = match composition {
            Some(composition) => composition.clone(),
            None => self.start_composition(ec)?,
        };
        let range = unsafe { composition.GetRange() }?;
        unsafe { range.SetText(ec, 0, &flat.utf16)? };

        if let Ok(property) = unsafe { self.context.GetProperty(&GUID_PROP_ATTRIBUTE) } {
            for span in &flat.spans {
                let Some(atom) = self.atoms.atom(span.style) else {
                    continue;
                };
                // Collapse to the composition start first: both shifts are then offsets from it.
                let Ok(sub) = collapsed_start(ec, &range) else {
                    continue;
                };
                if shift_forward(ec, &sub, span.start, span.end).is_err() {
                    continue;
                }
                let variant = VARIANT::from(atom as i32);
                let _ = unsafe { property.SetValue(ec, &sub, &variant) };
            }
        }

        let caret = collapsed_start(ec, &range)?;
        shift_forward(ec, &caret, flat.cursor_utf16, flat.cursor_utf16)?;
        select(ec, &self.context, &caret)?;
        self.store_caret(ec, &caret, &range);
        *self.composition_out.borrow_mut() = Some(composition);
        Ok(())
    }

    fn start_composition(&self, ec: u32) -> Result<ITfComposition> {
        let factory = self.context.cast::<ITfContextComposition>()?;
        let range = selection_range(&self.context, ec)?;
        match &self.sink {
            Some(sink) => unsafe { factory.StartComposition(ec, &range, sink) },
            None => unsafe { factory.StartComposition(ec, &range, None::<&ITfCompositionSink>) },
        }
    }

    /// Records the screen position of the preedit caret so the candidate window can anchor to it.
    ///
    /// `GetTextExt` on a zero-width collapsed range usually reports `left == right` on Win32/TSF, so
    /// the enclosing `span` is measured first and the collapsed caret only as a fallback.
    fn store_caret(&self, ec: u32, caret: &ITfRange, span: &ITfRange) {
        let Ok(view) = (unsafe { self.context.GetActiveView() }) else {
            return;
        };
        let rect = text_ext(&view, ec, span).or_else(|| text_ext(&view, ec, caret));
        if let Some(rect) = rect {
            *self.caret_out.borrow_mut() = Some(rect);
        }
    }
}

impl ITfEditSession_Impl for RenderEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let mut composition = self.composition.as_ref();
        if let Some(commit) = self
            .update
            .commit_text
            .as_deref()
            .filter(|text| !text.is_empty())
        {
            match composition {
                Some(active) => {
                    self.commit_into_composition(ec, commit, active)?;
                    // `EndComposition` terminated the composition; it is no longer usable.
                    composition = None;
                }
                None => insert_at_selection(ec, &self.context, &to_utf16(commit))?,
            }
        }
        if self.update.preedit.is_empty() {
            self.clear_preedit(ec, composition)
        } else {
            self.render_preedit(ec, composition)
        }
    }
}
