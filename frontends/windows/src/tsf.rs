//! The Nayuta text service: the TSF object Windows instantiates for every activated application.
//!
//! `NayutaTextService` implements the TIP entry points (`ITfTextInputProcessorEx`), the two TSF
//! sinks that drive typing (`ITfThreadMgrEventSink`, `ITfKeyEventSink`), the composition sink and
//! the display attribute provider.
//!
//! Everything runs on the host's STA thread and all daemon traffic goes through [`TsfClient`], so a
//! missing or crashed `nayuta-daemon.exe` degrades to plain typing instead of broken typing. State
//! is behind a `RefCell` reached only through `try_borrow_mut`, because TSF re-enters the service
//! from inside edit sessions (`OnCompositionTerminated` during `EndComposition`); a re-entrant call
//! must skip rather than panic.

// COM vtable methods are safe Rust functions receiving raw pointers from the TSF runtime.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::RefCell;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use nayuta_proto::keymap::Action;
use nayuta_proto::{KeyCode, KeyEvent, Modifiers, UiUpdate};
use windows::core::{
    implement, ComObject, Error, IUnknown, IUnknownImpl, Interface, Ref, Result, BOOL, GUID, PWSTR,
};
use windows::Win32::Foundation::{
    CloseHandle, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_POINTER, FALSE, LPARAM, POINT, RECT, TRUE,
    WPARAM,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_I2, VT_I4, VT_INT, VT_UI4};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardState, MapVirtualKeyW, ToUnicodeEx, MAPVK_VK_TO_VSC, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, IEnumTfDisplayAttributeInfo, ITfCategoryMgr, ITfCompartment,
    ITfCompartmentEventSink, ITfCompartmentEventSink_Impl, ITfCompartmentMgr, ITfComposition,
    ITfCompositionSink, ITfCompositionSink_Impl, ITfContext, ITfDisplayAttributeInfo,
    ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfEditSession,
    ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLangBarItemMgr, ITfSource,
    ITfTextInputProcessor, ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl,
    ITfTextInputProcessor_Impl, ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_FULLSHAPE, TF_CONVERSIONMODE_NATIVE,
    TF_CONVERSIONMODE_ROMAN, TF_ES_READ, TF_ES_READWRITE, TF_ES_SYNC, TF_PRESERVEDKEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
};

use crate::app_filter::{FocusedApp, ProcessIdentity};
use crate::candidate_window::CandidateWindow;
use crate::keymap_cache::{KeymapCache, RefreshHandle};
use crate::client::TsfClient;
use crate::display_attr;
use crate::edit_session::{take_slot, DisplayAtoms, ReadContextSession, RenderEditSession};
use crate::guids::{
    GUID_DISPLAY_ATTR_AMBIGUOUS, GUID_DISPLAY_ATTR_INPUT, GUID_DISPLAY_ATTR_SELECTED,
};
use crate::keys;
use crate::langbar::{LangBarActions, LangBarHandle};
use crate::timer::LiveTimer;

/// A preserved key currently registered with `ITfKeystrokeMgr::PreserveKey`.
struct PreservedBinding {
    guid: GUID,
    prekey: TF_PRESERVEDKEY,
    action: Action,
}

/// Mutable state of one activated text service instance.
struct ServiceState {
    thread_mgr: Option<ITfThreadMgr>,
    keystroke_mgr: Option<ITfKeystrokeMgr>,
    thread_event_source: Option<(ITfSource, u32)>,
    /// `ITfSource` of the open/close compartment plus the cookie of the advised sink.
    openclose_sink: Option<(ITfCompartment, u32)>,
    /// `ITfClientId` handed out by TSF in `Activate`.
    client_id: u32,
    /// Keyboard open/close compartment state (Japanese input ON/OFF).
    open: bool,
    /// Mode-switch bindings; refreshed from the daemon in the background.
    keymap: KeymapCache,
    /// Background keymap refresher, alive while this service is activated.
    keymap_refresh: Option<RefreshHandle>,
    /// Active `PreserveKey` registrations on `keystroke_mgr`.
    preserved_keys: Vec<PreservedBinding>,
    /// `KeymapCache::generation()` that `preserved_keys` currently mirrors.
    preserved_generation: u64,
    /// Whether `preserved_keys` were cleared because the focused app is excluded.
    preserved_excluded: bool,
    /// Focused window and its process, so an excluded application is never taken over.
    focused_app: FocusedApp,
    /// Whether `open` was forced off because the focused application is excluded.
    ///
    /// Remembered so leaving the application restores the user's own mode instead of turning
    /// Japanese input back on everywhere.
    excluded_suppression: bool,
    client: TsfClient,
    atoms: DisplayAtoms,
    composition: Option<ITfComposition>,
    /// Context the composition lives in, reused when a request arrives without one.
    context: Option<ITfContext>,
    /// Last known screen caret, used to anchor the candidate window.
    caret: Option<RECT>,
    window: Option<CandidateWindow>,
    timer: Option<LiveTimer>,
    /// This object as `ITfKeyEventSink`, needed to advise the keystroke manager.
    key_sink: Option<ITfKeyEventSink>,
    /// This object as `ITfCompositionSink`, passed to `StartComposition`.
    composition_sink: Option<ITfCompositionSink>,
    /// Language-bar button and the manager it was added to (removed on deactivate).
    langbar: Option<LangBarHandle>,
    langbar_mgr: Option<ITfLangBarItemMgr>,
}

impl ServiceState {
    fn new() -> Self {
        ServiceState {
            thread_mgr: None,
            keystroke_mgr: None,
            thread_event_source: None,
            openclose_sink: None,
            client_id: 0,
            open: true,
            keymap: load_keymap(),
            keymap_refresh: None,
            preserved_keys: Vec::new(),
            preserved_generation: u64::MAX,
            preserved_excluded: false,
            focused_app: FocusedApp::new(),
            excluded_suppression: false,
            client: TsfClient::for_module(),
            atoms: DisplayAtoms::default(),
            composition: None,
            context: None,
            caret: None,
            window: None,
            timer: None,
            key_sink: None,
            composition_sink: None,
            langbar: None,
            langbar_mgr: None,
        }
    }
}

/// Interfaces of this object needed to advise sinks and start compositions.
struct Sinks {
    key: ITfKeyEventSink,
    thread: ITfThreadMgrEventSink,
    composition: ITfCompositionSink,
    compartment: ITfCompartmentEventSink,
}

/// The Nayuta TSF text service.
#[implement(
    ITfTextInputProcessorEx,
    ITfTextInputProcessor,
    ITfThreadMgrEventSink,
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfCompartmentEventSink,
    ITfDisplayAttributeProvider
)]
pub struct NayutaTextService {
    state: Rc<RefCell<ServiceState>>,
}

impl fmt::Debug for NayutaTextService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NayutaTextService").finish_non_exhaustive()
    }
}

impl Default for NayutaTextService {
    fn default() -> Self {
        Self::new()
    }
}

impl NayutaTextService {
    /// Idle service; `Activate` wires it to the thread manager.
    ///
    /// Every instance pins the DLL for as long as it lives, exactly like [`ClassFactory`]; `Drop`
    /// releases that reference, so construction and destruction stay symmetric.
    pub fn new() -> Self {
        crate::add_ref();
        NayutaTextService {
            state: Rc::new(RefCell::new(ServiceState::new())),
        }
    }

    fn activate(&self, thread_mgr: &ITfThreadMgr, tid: u32, sinks: Sinks) -> Result<()> {
        // Idempotent: covers hosts that activate the service without going through
        // `DllGetClassObject` in this process (e.g. a cached COM object).
        crate::log::init();
        let shared = Rc::clone(&self.state);
        let Ok(mut state) = self.state.try_borrow_mut() else {
            tracing::debug!("activate skipped: service state is already borrowed");
            return Ok(());
        };
        state.thread_mgr = Some(thread_mgr.clone());
        state.client_id = tid;
        state.key_sink = Some(sinks.key.clone());
        state.composition_sink = Some(sinks.composition);

        let thread_sink = match thread_mgr.cast::<ITfSource>() {
            Ok(source) => {
                let sink: IUnknown = sinks.thread.cast()?;
                match unsafe {
                    source.AdviseSink(&<ITfThreadMgrEventSink as Interface>::IID, &sink)
                } {
                    Ok(cookie) => {
                        state.thread_event_source = Some((source, cookie));
                        tracing::info!(cookie, "advised ITfThreadMgrEventSink");
                        true
                    }
                    Err(error) => {
                        tracing::warn!(%error, "AdviseSink(ITfThreadMgrEventSink) failed");
                        false
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "thread manager has no ITfSource");
                false
            }
        };
        let key_sink = match thread_mgr.cast::<ITfKeystrokeMgr>() {
            Ok(keystroke_mgr) => {
                match unsafe { keystroke_mgr.AdviseKeyEventSink(tid, &sinks.key, true) } {
                    Ok(()) => {
                        state.keystroke_mgr = Some(keystroke_mgr);
                        tracing::info!(client_id = tid, "advised ITfKeyEventSink");
                        true
                    }
                    Err(error) => {
                        tracing::error!(client_id = tid, %error, "AdviseKeyEventSink failed");
                        false
                    }
                }
            }
            Err(error) => {
                tracing::error!(%error, "thread manager has no ITfKeystrokeMgr");
                false
            }
        };

        state.atoms = match resolve_display_atoms() {
            Some(atoms) => atoms,
            None => {
                tracing::warn!("display attribute GUIDs could not be registered");
                DisplayAtoms::default()
            }
        };
        // The TSF open/close compartment is the single source of truth for Japanese input ON/OFF:
        // adopt whatever the thread already holds so a mode chosen earlier (Win+Space, the taskbar
        // indicator, another text service) is not silently overridden. A thread that has never seen
        // the compartment starts in Japanese mode, as before.
        let open = read_compartment_open(&state).unwrap_or(true);
        state.open = open;
        let openclose_sink = advise_openclose(&mut state, &sinks.compartment);
        write_open(&mut state, open);

        state.window = CandidateWindow::new();
        let weak = Rc::downgrade(&self.state);
        let notify_weak = Rc::downgrade(&self.state);
        let timer = LiveTimer::with_notify(
            Rc::new(move || live_timer_fired(&weak)),
            Some(Rc::new(move || sync_preserved_keys_from_weak(&notify_weak))),
        );
        let notifier = timer.as_ref().map(LiveTimer::notifier);
        state.timer = timer;

        // The keymap lives in the daemon (an AppContainer host cannot read `config.toml`), so
        // start the refresher here: one request now, then on focus gain or every 60 s until
        // deactivate. When the background thread sees a new keymap it posts to the STA window so
        // `PreserveKey` registrations update before the next keystroke.
        let on_change: Option<Arc<dyn Fn() + Send + Sync>> = notifier.map(|notifier| {
            let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || notifier.notify());
            cb
        });
        let keymap_refresh = state
            .keymap
            .spawn_refresh_with_notify(state.client.config().clone(), on_change);
        state.keymap_refresh = keymap_refresh;
        let (excluded, _) = exclusion_gate(&mut state);
        sync_preserved_keys(&mut state, excluded);

        let langbar = add_langbar(&mut state, thread_mgr, &shared);
        tracing::info!(
            client_id = tid,
            open,
            thread_sink,
            key_sink,
            langbar,
            openclose_sink,
            daemon_endpoint = %state.client.config().endpoint,
            "nayuta text service activated"
        );
        Ok(())
    }

    fn deactivate(&self) -> Result<()> {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        // Stop the refresher before tearing down the timer window or client, so it never posts
        // into a destroyed window or uses a half-closed daemon connection.
        if let Some(handle) = state.keymap_refresh.take() {
            handle.shutdown();
        }
        state.composition = None;
        if let Some(timer) = &mut state.timer {
            timer.destroy();
        }
        state.timer = None;
        if let Some(window) = &mut state.window {
            window.destroy();
        }
        state.window = None;
        if let (Some(mgr), Some(langbar)) = (state.langbar_mgr.take(), state.langbar.take()) {
            let _ = unsafe { mgr.RemoveItem(&langbar.item) };
        }
        if let Some((compartment, cookie)) = state.openclose_sink.take() {
            if let Ok(source) = compartment.cast::<ITfSource>() {
                let _ = unsafe { source.UnadviseSink(cookie) };
            }
        }
        if let Some((source, cookie)) = state.thread_event_source.take() {
            let _ = unsafe { source.UnadviseSink(cookie) };
        }
        unpreserve_all(&mut state);
        if let Some(keystroke_mgr) = state.keystroke_mgr.take() {
            let _ = unsafe { keystroke_mgr.UnadviseKeyEventSink(state.client_id) };
        }
        state.client.shutdown();
        // Break the reference cycles this object holds on itself.
        state.key_sink = None;
        state.composition_sink = None;
        state.thread_mgr = None;
        state.context = None;
        state.caret = None;
        tracing::info!("nayuta text service deactivated");
        Ok(())
    }
}

impl Drop for NayutaTextService {
    fn drop(&mut self) {
        crate::release_ref();
    }
}

impl ITfTextInputProcessor_Impl for NayutaTextService_Impl {
    fn Activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32) -> Result<()> {
        activate_self(self, ptim, tid)
    }

    fn Deactivate(&self) -> Result<()> {
        self.deactivate()
    }
}

impl ITfTextInputProcessorEx_Impl for NayutaTextService_Impl {
    fn ActivateEx(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32, _dwflags: u32) -> Result<()> {
        activate_self(self, ptim, tid)
    }
}

/// TSF calls `Activate`/`ActivateEx` on the COM object; the service needs its own interfaces so it
/// can advise the keystroke manager and act as a composition sink.
fn activate_self(
    service: &NayutaTextService_Impl,
    ptim: Ref<'_, ITfThreadMgr>,
    tid: u32,
) -> Result<()> {
    let Some(thread_mgr) = ptim.cloned() else {
        return Ok(());
    };
    let object = service.to_object();
    let sinks = Sinks {
        key: object.to_interface(),
        thread: object.to_interface(),
        composition: object.to_interface(),
        compartment: object.to_interface(),
    };
    service.activate(&thread_mgr, tid, sinks)
}

impl ITfThreadMgrEventSink_Impl for NayutaTextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnSetFocus(
        &self,
        pdimfocus: Ref<'_, ITfDocumentMgr>,
        pdimprevfocus: Ref<'_, ITfDocumentMgr>,
    ) -> Result<()> {
        // Focus moved away from a document (or the thread lost focus): commit/abandon the
        // composition and stop the live timer.
        if pdimfocus.is_null() || !pdimprevfocus.is_null() {
            focus_out(&self.state);
        }
        if !pdimfocus.is_null() {
            focus_in_refresh(&self.state);
        }
        Ok(())
    }

    fn OnPushContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
        Ok(())
    }

    fn OnPopContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
        Ok(())
    }
}

impl ITfKeyEventSink_Impl for NayutaTextService_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        if fforeground.as_bool() {
            focus_in_refresh(&self.state);
        } else {
            focus_out(&self.state);
        }
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        _pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Result<BOOL> {
        let (eat, notify_sinks) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                tracing::debug!("OnTestKeyDown: state borrowed; passing key through");
                return Ok(FALSE);
            };
            // An excluded application (game, remote desktop, editor with its own completion) gets
            // every key verbatim, including the mode keys: the user asked us not to interfere.
            let (excluded, notify_sinks) = exclusion_gate(&mut state);
            sync_preserved_keys(&mut state, excluded);
            if excluded {
                (false, notify_sinks)
            } else {
                let vk = virtual_key(wparam);
                let modifiers = current_modifiers();
                let translated = translated_char(vk);
                // One read-lock acquisition, then pure functions: the key path must stay
                // allocation-free and must not touch the refresh thread's state beyond this snapshot.
                let keymap = state.keymap.current();
                let eat = keys::should_eat_key(
                    &keymap,
                    vk,
                    translated,
                    modifiers,
                    state.open,
                    state.composition.is_some(),
                );
                tracing::debug!(
                    vk = format_args!("{vk:#04x}"),
                    ?modifiers,
                    translated = ?translated,
                    open = state.open,
                    composing = state.composition.is_some(),
                    eat,
                    "OnTestKeyDown"
                );
                (eat, notify_sinks)
            }
        };
        if notify_sinks.is_some() {
            crate::langbar::notify_update(notify_sinks.as_ref());
        }
        Ok(BOOL::from(eat))
    }

    fn OnTestKeyUp(
        &self,
        _pic: Ref<'_, ITfContext>,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Result<BOOL> {
        Ok(FALSE)
    }

    fn OnKeyDown(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        let context = match pic.cloned() {
            Some(context) => Some(context),
            None => match self.state.try_borrow() {
                Ok(state) => state.context.clone(),
                Err(_) => {
                    tracing::debug!("OnKeyDown: state borrowed; passing key through");
                    return Ok(FALSE);
                }
            },
        };
        let vk = virtual_key(wparam);
        // The exclusion gate mutates the cache (one lookup per focus change), so it needs a
        // mutable borrow before the decision borrow below.
        let (excluded, notify_sinks) = match self.state.try_borrow_mut() {
            Ok(mut state) => {
                let (excluded, notify_sinks) = exclusion_gate(&mut state);
                sync_preserved_keys(&mut state, excluded);
                (excluded, notify_sinks)
            }
            Err(_) => {
                tracing::debug!("OnKeyDown: state borrowed; passing key through");
                return Ok(FALSE);
            }
        };
        if notify_sinks.is_some() {
            crate::langbar::notify_update(notify_sinks.as_ref());
        }
        if excluded {
            return Ok(FALSE);
        }
        let modifiers = current_modifiers();
        let translated = translated_char(vk);
        // One borrow for every decision: these are pure functions of the state and the keymap.
        let (open, composing, mode, eat) = match self.state.try_borrow() {
            Ok(state) => {
                let composing = state.composition.is_some();
                let keymap = state.keymap.current();
                let mode = keys::mode_action(
                    &keymap,
                    vk,
                    translated,
                    modifiers,
                    state.open,
                    composing,
                );
                let eat = keys::should_eat_key(
                    &keymap,
                    vk,
                    translated,
                    modifiers,
                    state.open,
                    composing,
                );
                (state.open, composing, mode, eat)
            }
            Err(_) => {
                tracing::debug!("OnKeyDown: state borrowed; passing key through");
                return Ok(FALSE);
            }
        };
        if let Some(action) = mode {
            tracing::info!(
                vk = format_args!("{vk:#04x}"),
                ?modifiers,
                open,
                composing,
                ?action,
                "IME mode key"
            );
            apply_toggle_action(&self.state, context.as_ref(), action);
            return Ok(TRUE);
        }

        tracing::debug!(
            vk = format_args!("{vk:#04x}"),
            ?modifiers,
            translated = ?translated,
            open,
            composing,
            eat,
            "OnKeyDown"
        );
        if !eat {
            return Ok(FALSE);
        }
        let Some(context) = context else {
            tracing::debug!("OnKeyDown: no context; passing key through");
            return Ok(FALSE);
        };
        let Some(key) = keys::translate_vk(vk, translated, modifiers) else {
            tracing::debug!(
                vk = format_args!("{vk:#04x}"),
                "OnKeyDown: key does not translate"
            );
            return Ok(FALSE);
        };

        let surrounding = read_surrounding(&self.state, &context);
        let context_before = surrounding.as_ref().map(|(before, _)| before.as_str());
        let context_after = surrounding.as_ref().map(|(_, after)| after.as_str());
        tracing::trace!(
            context_chars = context_before.map_or(0, str::len),
            right_context_chars = context_after.map_or(0, str::len),
            "OnKeyDown: surrounding context read"
        );
        let update = match self.state.try_borrow_mut() {
            Ok(mut state) => {
                state.context = Some(context.clone());
                state
                    .client
                    .process_key(&key, context_before, context_after)
            }
            Err(_) => {
                tracing::debug!("OnKeyDown: state borrowed before daemon call; passing through");
                return Ok(FALSE);
            }
        };
        let Some(update) = update else {
            // The daemon is unavailable: forward the key so typing still works.
            tracing::debug!(
                key = ?key.code,
                "OnKeyDown: no daemon update; passing key through to the application"
            );
            return Ok(FALSE);
        };

        let handled = update.handled;
        let needs_render = update.commit_text.is_some()
            || !update.preedit.is_empty()
            || update.candidates.is_some()
            || update.aux_text.is_some();
        tracing::debug!(
            key = ?key.code,
            handled,
            needs_render,
            preedit_chars = update.preedit.iter().map(|span| span.text.chars().count()).sum::<usize>(),
            commit_chars = update.commit_text.as_deref().map_or(0, str::len),
            candidates = update.candidates.as_ref().map_or(0, |list| list.items.len()),
            "OnKeyDown: daemon update"
        );
        if handled || needs_render {
            apply_update(&self.state, &context, update);
        }
        Ok(BOOL::from(handled))
    }

    fn OnKeyUp(&self, _pic: Ref<'_, ITfContext>, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(FALSE)
    }

    fn OnPreservedKey(&self, pic: Ref<'_, ITfContext>, rguid: *const GUID) -> Result<BOOL> {
        if rguid.is_null() {
            return Ok(FALSE);
        }
        let guid = unsafe { *rguid };
        let (notify_sinks, matched) = match self.state.try_borrow_mut() {
            Ok(mut state) => {
                let (excluded, notify_sinks) = exclusion_gate(&mut state);
                sync_preserved_keys(&mut state, excluded);
                if excluded {
                    (notify_sinks, None)
                } else {
                    let matched = state
                        .preserved_keys
                        .iter()
                        .find(|entry| entry.guid == guid)
                        .map(|entry| {
                            let context = pic.cloned().or_else(|| state.context.clone());
                            (context, entry.action, state.open, state.composition.is_some())
                        });
                    (notify_sinks, matched)
                }
            }
            Err(_) => return Ok(FALSE),
        };
        if notify_sinks.is_some() {
            crate::langbar::notify_update(notify_sinks.as_ref());
        }
        let Some((context, action, open, composing)) = matched else {
            return Ok(FALSE);
        };
        tracing::info!(open, composing, ?action, "IME preserved mode key");
        apply_toggle_action(&self.state, context.as_ref(), action);
        Ok(TRUE)
    }
}

impl ITfCompositionSink_Impl for NayutaTextService_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        _pcomposition: Ref<'_, ITfComposition>,
    ) -> Result<()> {
        // Called synchronously from inside our own `EndComposition`: in that case the caller already
        // updates the composition handle, so skipping the re-entrant borrow is correct.
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.composition = None;
            if let Some(timer) = &mut state.timer {
                timer.disarm();
            }
            if let Some(window) = &mut state.window {
                window.hide();
            }
            let _ = state.client.reset();
        }
        Ok(())
    }
}

impl ITfCompartmentEventSink_Impl for NayutaTextService_Impl {
    fn OnChange(&self, rguid: *const GUID) -> Result<()> {
        if rguid.is_null() {
            return Ok(());
        }
        let guid = unsafe { *rguid };
        if guid != GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
            return Ok(());
        }
        // The compartment is the source of truth. This fires both for our own `SetValue` and for
        // a mode change made by Windows (Win+Space, the taskbar indicator, another text service),
        // so the stored flag is re-read rather than inferred.
        let (open, sinks, stranded) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                // Re-entered from inside our own `SetValue`: the writer already mirrored the flag
                // and repaints the language bar itself.
                return Ok(());
            };
            let Some(open) = read_compartment_open(&state) else {
                return Ok(());
            };
            if state.open == open {
                return Ok(());
            }
            state.open = open;
            // A composition left behind by an external close would keep its underline on screen
            // while the keys start going to the application, so it is settled here too — the
            // same commit-then-switch the keyboard path does.
            let stranded = if !open && state.composition.is_some() {
                state.context.clone()
            } else {
                None
            };
            (
                open,
                state.langbar.as_ref().map(|bar| bar.sinks.clone()),
                stranded,
            )
        };
        tracing::info!(open, "IME mode changed externally");
        if let Some(context) = stranded {
            commit_and_clear(&self.state, &context, true);
        }
        // Repaint after the borrow ends: `OnUpdate` re-enters this item's `GetText`/`GetStatus`.
        crate::langbar::notify_update(sinks.as_ref());
        Ok(())
    }
}

impl ITfDisplayAttributeProvider_Impl for NayutaTextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        Ok(display_attr::enumerator())
    }

    fn GetDisplayAttributeInfo(&self, guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
        if guid.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let guid = unsafe { *guid };
        let style = display_attr::Style::from_guid(&guid)
            .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
        let info: ITfDisplayAttributeInfo = display_attr::DisplayAttributeInfo::new(style).into();
        Ok(info)
    }
}

/// `IClassFactory` that vends [`NayutaTextService`] instances to TSF.
#[derive(Debug)]
#[implement(IClassFactory)]
pub struct ClassFactory;

impl ClassFactory {
    /// Factory instance; keeps the DLL loaded until COM releases it.
    pub fn new() -> Self {
        crate::add_ref();
        ClassFactory
    }
}

impl Drop for ClassFactory {
    fn drop(&mut self) {
        crate::release_ref();
    }
}

impl Default for ClassFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut core::ffi::c_void,
    ) -> Result<()> {
        if !punkouter.is_null() {
            return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
        }
        if riid.is_null() || ppvobject.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        unsafe { *ppvobject = std::ptr::null_mut() };
        // The service counts itself in `new` and `Drop` counts it out, so a failed `QueryInterface`
        // needs no manual fixup: dropping `unknown` here is the single release.
        let unknown: IUnknown = ComObject::new(NayutaTextService::new()).into_interface();
        let result = unsafe { unknown.query(riid, ppvobject) };
        if result.is_err() {
            return Err(Error::from_hresult(result));
        }
        Ok(())
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        if flock.as_bool() {
            crate::add_ref();
        } else {
            crate::release_ref();
        }
        Ok(())
    }
}

fn virtual_key(wparam: WPARAM) -> u16 {
    (wparam.0 & 0xFFFF) as u16
}

fn current_modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
    Modifiers {
        shift: down(VK_SHIFT.0),
        ctrl: down(VK_CONTROL.0),
        alt: down(VK_MENU.0),
        super_key: down(VK_LWIN.0) || down(VK_RWIN.0),
    }
}

/// UTF-16 character produced by `vk` with the current layout, or `None` for non-printing keys.
///
/// `ToUnicodeEx` keeps dead-key state inside the keyboard layout, so a dead key is translated twice
/// to consume the pending state immediately; otherwise the next real key press would be swallowed.
fn translated_char(vk: u16) -> Option<char> {
    let mut key_state = [0u8; 256];
    if unsafe { GetKeyboardState(&mut key_state) }.is_err() {
        return None;
    }
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) };
    let mut buffer = [0u16; 8];
    let count = unsafe { ToUnicodeEx(u32::from(vk), scan, &key_state, &mut buffer, 0, None) };
    if count < 0 {
        // Dead key: flush the pending accent so the next key translates normally.
        unsafe { ToUnicodeEx(u32::from(vk), scan, &key_state, &mut buffer, 0, None) };
        return None;
    }
    if count == 0 {
        return None;
    }
    char::from_u32(u32::from(buffer[0]))
}

/// Reads the text before and after the composition (or the caret) for context-aware conversion.
fn read_surrounding(
    state: &Rc<RefCell<ServiceState>>,
    context: &ITfContext,
) -> Option<(String, String)> {
    let (composition_range, tid) = match state.try_borrow() {
        Ok(state) => (
            state
                .composition
                .as_ref()
                .and_then(|composition| unsafe { composition.GetRange() }.ok()),
            state.client_id,
        ),
        Err(_) => return None,
    };
    let (session, out) = ReadContextSession::new(context, composition_range.as_ref());
    let session: ITfEditSession = session.into();
    let requested = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READ) };
    match requested {
        Ok(hr) if hr.is_ok() => take_slot(&out),
        Ok(hr) => {
            tracing::debug!(client_id = tid, ?hr, "read-context edit session rejected");
            None
        }
        Err(error) => {
            tracing::debug!(client_id = tid, %error, "read-context RequestEditSession failed");
            None
        }
    }
}

/// Renders one daemon update and refreshes the candidate window, caret and live timer.
fn apply_update(state: &Rc<RefCell<ServiceState>>, context: &ITfContext, update: UiUpdate) {
    let (tid, atoms, composition, sink) = match state.try_borrow() {
        Ok(state) => (
            state.client_id,
            state.atoms,
            state.composition.clone(),
            state.composition_sink.clone(),
        ),
        Err(_) => return,
    };

    let (session, composition_out, caret_out) = RenderEditSession::new(
        context,
        sink.as_ref(),
        composition.as_ref(),
        update.clone(),
        atoms,
    );
    let session: ITfEditSession = session.into();
    match unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) } {
        Ok(hr) if hr.is_ok() => tracing::debug!(client_id = tid, "render edit session applied"),
        Ok(hr) => tracing::warn!(client_id = tid, ?hr, "TSF rejected the render edit session"),
        Err(error) => tracing::warn!(
            client_id = tid,
            %error,
            "RequestEditSession failed for the render edit session"
        ),
    }

    let weak = Rc::downgrade(state);
    let Ok(mut state) = state.try_borrow_mut() else {
        return;
    };
    state.composition = take_slot(&composition_out);
    if let Some(rect) = take_slot(&caret_out) {
        state.caret = Some(rect);
    }
    if state.caret.is_none()
        && update
            .candidates
            .as_ref()
            .is_some_and(|list| !list.items.is_empty())
    {
        // TSF sometimes cannot measure the preedit at all; anchoring at the mouse cursor keeps the
        // candidate window visible instead of silently failing to show it.
        state.caret = cursor_rect();
    }
    state.context = Some(context.clone());

    if let Some(timer) = &mut state.timer {
        match update.live_convert_after_ms {
            Some(after_ms) => timer.arm(after_ms),
            None => timer.disarm(),
        }
    }

    let caret = state.caret;
    match (&update.candidates, caret) {
        (Some(list), Some(caret)) if !list.items.is_empty() => {
            if let Some(window) = &mut state.window {
                let on_select: Rc<dyn Fn(usize)> = Rc::new(move |index: usize| {
                    if let Some(state) = weak.upgrade() {
                        select_candidate(&state, index);
                    }
                });
                window.show(list, update.aux_text.as_deref(), caret, on_select);
            }
        }
        _ => {
            if let Some(window) = &mut state.window {
                window.hide();
            }
        }
    }
}

/// A 1x20 `RECT` at the mouse cursor, used when TSF cannot report the preedit position.
fn cursor_rect() -> Option<RECT> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return None;
    }
    Some(RECT {
        left: point.x,
        top: point.y,
        right: point.x + 1,
        bottom: point.y + 20,
    })
}

fn select_candidate(state: &Rc<RefCell<ServiceState>>, index: usize) {
    let context = match state.try_borrow() {
        Ok(state) => match state.context.clone() {
            Some(context) => context,
            None => return,
        },
        Err(_) => return,
    };
    let surrounding = read_surrounding(state, &context);
    let context_before = surrounding.as_ref().map(|(before, _)| before.as_str());
    let context_after = surrounding.as_ref().map(|(_, after)| after.as_str());
    let update = match state.try_borrow_mut() {
        Ok(mut state) => state
            .client
            .select_candidate(index, context_before, context_after),
        Err(_) => return,
    };
    if let Some(update) = update {
        apply_update(state, &context, update);
    }
}

fn live_timer_fired(weak: &Weak<RefCell<ServiceState>>) {
    let Some(state) = weak.upgrade() else {
        return;
    };
    let context = match state.try_borrow() {
        Ok(state) => state.context.clone(),
        Err(_) => return,
    };
    let Some(context) = context else {
        return;
    };
    let surrounding = read_surrounding(&state, &context);
    let context_before = surrounding.as_ref().map(|(before, _)| before.as_str());
    let context_after = surrounding.as_ref().map(|(_, after)| after.as_str());
    let update = match state.try_borrow_mut() {
        Ok(mut state) => state
            .client
            .trigger_live_convert(context_before, context_after),
        Err(_) => return,
    };
    if let Some(update) = update {
        apply_update(&state, &context, update);
    }
}

/// Ends the composition, hides the candidate window and clears the daemon session on focus loss.
fn focus_out(state: &Rc<RefCell<ServiceState>>) {
    let (composing, context) = match state.try_borrow() {
        Ok(state) => (state.composition.is_some(), state.context.clone()),
        Err(_) => return,
    };
    if let (true, Some(context)) = (composing, context) {
        // Ending the composition inside the document is what removes the underline; dropping the
        // `ITfComposition` alone would leave the host showing a stuck preedit.
        let update = match state.try_borrow_mut() {
            Ok(mut state) => state.client.focus_out(),
            Err(_) => None,
        };
        apply_update(
            state,
            &context,
            update.unwrap_or_else(UiUpdate::passthrough),
        );
    }
    let Ok(mut state) = state.try_borrow_mut() else {
        return;
    };
    if let Some(timer) = &mut state.timer {
        timer.disarm();
    }
    if let Some(window) = &mut state.window {
        window.hide();
    }
    state.composition = None;
    state.context = None;
    state.caret = None;
    // Leaving the window must re-query on the next one, even if it is the same application: the
    // user may have changed the exclusion list in between.
    state.focused_app.invalidate();
}

/// Wakes the background settings refresher on focus gain and syncs preserved keys and mode.
fn focus_in_refresh(state: &Rc<RefCell<ServiceState>>) {
    let notify_sinks = {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        state.focused_app.invalidate();
        if let Some(handle) = &state.keymap_refresh {
            handle.trigger();
        }
        let mut notify_sinks = None;
        if let Some(comp_open) = read_compartment_open(&state) {
            if comp_open != state.open {
                state.open = comp_open;
                notify_sinks = state.langbar.as_ref().map(|bar| bar.sinks.clone());
            }
        }
        let (excluded, gate_sinks) = exclusion_gate(&mut state);
        sync_preserved_keys(&mut state, excluded);
        gate_sinks.or(notify_sinks)
    };
    if notify_sinks.is_some() {
        crate::langbar::notify_update(notify_sinks.as_ref());
    }
}

/// STA callback invoked when the background refresh thread updated `KeymapCache`.
fn sync_preserved_keys_from_weak(weak: &Weak<RefCell<ServiceState>>) {
    let Some(state) = weak.upgrade() else {
        return;
    };
    let notify_sinks = {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        let (excluded, notify_sinks) = exclusion_gate(&mut state);
        sync_preserved_keys(&mut state, excluded);
        notify_sinks
    };
    if notify_sinks.is_some() {
        crate::langbar::notify_update(notify_sinks.as_ref());
    }
}

/// Synchronizes `ITfKeystrokeMgr::PreserveKey` registrations with the cached keymap.
///
/// Must run on the host's STA thread; guarded by `(generation, excluded)` so the typing hot path
/// is two integer/bool comparisons when nothing changed.
fn sync_preserved_keys(state: &mut ServiceState, excluded: bool) {
    let generation = state.keymap.generation();
    if state.preserved_generation == generation && state.preserved_excluded == excluded {
        return;
    }
    unpreserve_all(state);
    state.preserved_generation = generation;
    state.preserved_excluded = excluded;
    if excluded {
        return;
    }
    let Some(keystroke_mgr) = state.keystroke_mgr.as_ref() else {
        return;
    };
    let keymap = state.keymap.current();
    let specs = keys::preserved_key_specs(&keymap);
    let desc = crate::text::to_utf16("Nayuta IME mode");
    for spec in specs {
        let guid = crate::guids::preserved_key_guid(spec.vk, spec.tf_modifiers).to_windows();
        let prekey = TF_PRESERVEDKEY {
            uVKey: u32::from(spec.vk),
            uModifiers: spec.tf_modifiers,
        };
        match unsafe { keystroke_mgr.PreserveKey(state.client_id, &guid, &prekey, &desc) } {
            Ok(()) => {
                tracing::debug!(
                    vk = format_args!("{:#04x}", spec.vk),
                    mods = spec.tf_modifiers,
                    action = ?spec.action,
                    "preserved IME mode key"
                );
                state.preserved_keys.push(PreservedBinding {
                    guid,
                    prekey,
                    action: spec.action,
                });
            }
            Err(error) => {
                tracing::debug!(
                    vk = format_args!("{:#04x}", spec.vk),
                    mods = spec.tf_modifiers,
                    %error,
                    "PreserveKey failed; falling back to OnTestKeyDown"
                );
            }
        }
    }
}

fn unpreserve_all(state: &mut ServiceState) {
    let Some(keystroke_mgr) = state.keystroke_mgr.as_ref() else {
        state.preserved_keys.clear();
        return;
    };
    for entry in state.preserved_keys.drain(..) {
        let _ = unsafe { keystroke_mgr.UnpreserveKey(&entry.guid, &entry.prekey) };
    }
}

/// Returns the thread's keyboard open/close compartment, when the thread manager has one.
fn openclose_compartment(state: &ServiceState) -> Option<ITfCompartment> {
    let thread_mgr = state.thread_mgr.as_ref()?;
    let compartments = thread_mgr.cast::<ITfCompartmentMgr>().ok()?;
    unsafe { compartments.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) }.ok()
}

/// Reads the open/close state stored in the TSF compartment.
fn read_compartment_open(state: &ServiceState) -> Option<bool> {
    let compartment = openclose_compartment(state)?;
    let value = unsafe { compartment.GetValue() }.ok()?;
    variant_bool(&value)
}

/// The mode-switch keymap used by this service.
///
/// `KeymapCache::new` starts with `Keymap::default()` (the previously hard-coded behaviour) and a
/// background thread refreshes it from `nayuta-daemon` (`GetConfig`); see
/// [`crate::keymap_cache`]. The file is never read directly here: an AppContainer host (Win11
/// Notepad, Edge) sees a redirected, empty `%APPDATA%`.
fn load_keymap() -> KeymapCache {
    KeymapCache::new()
}

/// Applies one mode-key action to the Japanese input state.
///
/// A live composition is committed first (with the text the user can see) instead of being
/// thrown away, which is what MS-IME and Google 日本語入力 do — a mistyped 半角/全角 must not
/// delete what was typed. Then the session is reset and the open/close compartment is written;
/// the `ITfCompartmentEventSink` callback that write provokes keeps `state.open` in sync with a
/// mode change made by Windows itself, and both paths repaint the language bar.
fn apply_toggle_action(
    state: &Rc<RefCell<ServiceState>>,
    context: Option<&ITfContext>,
    action: Action,
) {
    let (open, composing) = match state.try_borrow() {
        Ok(state) => (state.open, state.composition.is_some()),
        Err(_) => return,
    };
    let target = match action {
        Action::ToHiragana | Action::ToHiraganaOnly => true,
        Action::ToAlphanumeric => false,
        Action::ToggleOpen => !open,
    };

    // A composition that is already in the requested mode is left alone; switching *out* of a
    // composition commits what the user can see rather than deleting it. When idle, skip opening
    // an edit session so toggling works even before any composition or on read-only contexts.
    if composing {
        if target == open {
            return;
        }
        if let Some(context) = context {
            commit_and_clear(state, context, true);
        }
    }

    let Ok(mut state) = state.try_borrow_mut() else {
        return;
    };
    state.composition = None;
    let _ = state.client.reset();
    if target == state.open {
        return;
    }
    write_open(&mut state, target);
    let sinks = state.langbar.as_ref().map(|bar| bar.sinks.clone());
    drop(state);
    // Repaint here as well as in `OnChange`: TSF may deliver that callback synchronously from
    // inside `SetValue`, where the state is still borrowed and the sink has to bail out.
    crate::langbar::notify_update(sinks.as_ref());
    tracing::info!(open = target, ?action, "IME toggled");
}

/// Commits (or drops) the daemon-side composition and applies the resulting update.
///
/// Both branches end the host composition: the commit path writes the text into the composition
/// range and ends it (`edit_session.rs::commit_into_composition`), the other clears the range and
/// ends it (`edit_session.rs::clear_preedit`).
fn commit_and_clear(state: &Rc<RefCell<ServiceState>>, context: &ITfContext, commit: bool) {
    let sent = match state.try_borrow_mut() {
        Ok(mut state) if commit && state.client.session().is_some() => state
            .client
            .process_key(&KeyEvent::plain(KeyCode::Enter), None, None),
        Ok(mut state) => state.client.reset(),
        Err(_) => None,
    };
    apply_update(state, context, sent.unwrap_or_else(UiUpdate::passthrough));
}

/// Identifies the process owning the foreground window.
///
/// `PROCESS_QUERY_LIMITED_INFORMATION` deliberately: it is the only access right that succeeds on
/// a higher-integrity process (Task Manager, an elevated console) without `SeDebugPrivilege`, and
/// on protected processes it simply fails. A failure means "unknown", which is not "excluded" —
/// see [`FocusedApp::is_excluded`].
fn foreground_process() -> Option<ProcessIdentity> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    let queried = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    // Close before returning, on every path: an exit here would leak a handle per focus change.
    let _ = unsafe { CloseHandle(process) };
    queried.ok()?;
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    Some(ProcessIdentity::from_path(&path))
}

/// Refreshes the focused-application cache and reports whether the host is excluded.
///
/// Called from both key sinks: `OnTestKeyDown` decides whether we may claim the key, `OnKeyDown`
/// acts on it, and a key claimed by one but passed by the other would be swallowed outright.
fn excluded_focused_app(state: &mut ServiceState) -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    if !hwnd.is_invalid() {
        let handle = hwnd.0 as u64;
        state.focused_app.refresh(handle, foreground_process);
    }
    let exclusions = state.keymap.exclusions();
    state.focused_app.is_excluded(&exclusions)
}

/// Applies the exclusion gate, returning `(excluded, langbar_sink_to_notify)`.
///
/// When the focused application becomes excluded the text service closes Japanese input (the
/// compartment other text services and the taskbar read) and remembers that it did so, so losing
/// focus restores the user's own mode rather than leaving Japanese input enabled everywhere.
fn exclusion_gate(state: &mut ServiceState) -> (bool, Option<crate::langbar::SinkSlot>) {
    let excluded = excluded_focused_app(state);
    let mut changed = false;
    if excluded && !state.excluded_suppression {
        state.excluded_suppression = true;
        tracing::info!(
            app = ?state.focused_app.identity(),
            "focused application is excluded; closing Japanese input"
        );
        write_open(state, false);
        changed = true;
    } else if !excluded && state.excluded_suppression {
        state.excluded_suppression = false;
        tracing::info!("focused application is no longer excluded; reopening Japanese input");
        write_open(state, true);
        changed = true;
    }
    let notify = changed
        .then(|| state.langbar.as_ref().map(|bar| bar.sinks.clone()))
        .flatten();
    (excluded, notify)
}

/// Writes `open` into the service state, the TSF keyboard open/close compartment, and the
/// input-mode conversion compartment.
fn write_open(state: &mut ServiceState, open: bool) {
    state.open = open;
    if let Some(compartment) = openclose_compartment(state) {
        let value = VARIANT::from(i32::from(open));
        let _ = unsafe { compartment.SetValue(state.client_id, &value) };
    }
    if let Some(thread_mgr) = state.thread_mgr.as_ref() {
        if let Ok(compartments) = thread_mgr.cast::<ITfCompartmentMgr>() {
            if let Ok(conv) =
                unsafe { compartments.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION) }
            {
                let mode = if open {
                    TF_CONVERSIONMODE_NATIVE | TF_CONVERSIONMODE_FULLSHAPE | TF_CONVERSIONMODE_ROMAN
                } else {
                    TF_CONVERSIONMODE_ALPHANUMERIC
                };
                let value = VARIANT::from(mode as i32);
                let _ = unsafe { conv.SetValue(state.client_id, &value) };
            }
        }
    }
}

/// Advises this object as `ITfCompartmentEventSink` on the open/close compartment.
///
/// Without it, Win+Space, the taskbar input indicator or another text service switching the
/// profile leaves `state.open` stale, and the language-bar text and key routing disagree with what
/// Windows thinks the mode is.
fn advise_openclose(state: &mut ServiceState, sink: &ITfCompartmentEventSink) -> bool {
    let Some(compartment) = openclose_compartment(state) else {
        tracing::warn!("keyboard open/close compartment unavailable; mode changes are not tracked");
        return false;
    };
    let source = match compartment.cast::<ITfSource>() {
        Ok(source) => source,
        Err(error) => {
            tracing::warn!(%error, "open/close compartment has no ITfSource");
            return false;
        }
    };
    let unknown: IUnknown = match sink.cast() {
        Ok(unknown) => unknown,
        Err(error) => {
            tracing::warn!(%error, "compartment sink is not an IUnknown");
            return false;
        }
    };
    match unsafe { source.AdviseSink(&<ITfCompartmentEventSink as Interface>::IID, &unknown) } {
        Ok(cookie) => {
            state.openclose_sink = Some((compartment, cookie));
            tracing::info!(cookie, "advised ITfCompartmentEventSink(open/close)");
            true
        }
        Err(error) => {
            tracing::warn!(%error, "AdviseSink(ITfCompartmentEventSink) failed");
            false
        }
    }
}

/// Reads a compartment `VARIANT` as a boolean.
///
/// TSF stores the open/close flag as `VT_I4` (`1`/`0`), but the interface is a general-purpose
/// `VARIANT` compartment, so every integer and boolean shape is accepted.
fn variant_bool(value: &VARIANT) -> Option<bool> {
    unsafe {
        let vartype = value.Anonymous.Anonymous.vt;
        let body = &value.Anonymous.Anonymous.Anonymous;
        if vartype == VT_BOOL {
            return Some(body.boolVal.0 != 0);
        }
        let numeric = if vartype == VT_I2 {
            i64::from(body.iVal)
        } else if vartype == VT_I4 || vartype == VT_INT {
            i64::from(body.lVal)
        } else if vartype == VT_UI4 {
            i64::from(body.ulVal)
        } else {
            return None;
        };
        Some(numeric != 0)
    }
}

/// Creates the language-bar button and adds it to the thread's item manager.
///
/// A manager that is missing or rejects the item only costs the taskbar icon, never activation.
fn add_langbar(
    state: &mut ServiceState,
    thread_mgr: &ITfThreadMgr,
    shared: &Rc<RefCell<ServiceState>>,
) -> bool {
    // A host that re-activates without deactivating must not leave the old item registered.
    if let (Some(previous_mgr), Some(previous)) = (state.langbar_mgr.take(), state.langbar.take()) {
        let _ = unsafe { previous_mgr.RemoveItem(&previous.item) };
    }
    let Ok(mgr) = thread_mgr.cast::<ITfLangBarItemMgr>() else {
        tracing::warn!("thread manager has no ITfLangBarItemMgr; no taskbar indicator");
        return false;
    };

    let open_state = Rc::downgrade(shared);
    let is_open: Rc<dyn Fn() -> bool> = Rc::new(move || {
        open_state
            .upgrade()
            .and_then(|state| state.try_borrow().ok().map(|state| state.open))
            .unwrap_or(false)
    });
    let toggle_state = Rc::downgrade(shared);
    let toggle: Rc<dyn Fn()> = Rc::new(move || {
        if let Some(state) = toggle_state.upgrade() {
            toggle_open_from_langbar(&state);
        }
    });
    let restart_config = state.client.config().clone();
    let langbar = LangBarHandle::new(LangBarActions {
        is_open,
        toggle,
        open_settings: Rc::new(crate::client::launch_settings),
        restart_daemon: Rc::new(move || {
            crate::client::restart_daemon_in_background(restart_config.clone());
        }),
    });

    match unsafe { mgr.AddItem(&langbar.item) } {
        Ok(()) => {
            tracing::info!("added the Nayuta language-bar button");
            state.langbar = Some(langbar);
            state.langbar_mgr = Some(mgr);
            true
        }
        Err(error) => {
            tracing::warn!(%error, "ITfLangBarItemMgr::AddItem failed");
            false
        }
    }
}

/// Toggles Japanese input from the language-bar button, where no TSF context is available.
fn toggle_open_from_langbar(state: &Rc<RefCell<ServiceState>>) {
    let context = match state.try_borrow() {
        Ok(state) => state.context.clone(),
        Err(_) => return,
    };
    // One path for the keyboard, the language bar and the compartment sink: the compartment
    // callback repaints the button, so no extra `notify_update` is needed here.
    apply_toggle_action(state, context.as_ref(), Action::ToggleOpen);
}

/// Registers the three display attribute GUIDs and returns their `TfGuidAtom`s.
fn resolve_display_atoms() -> Option<DisplayAtoms> {
    let manager: ITfCategoryMgr = unsafe {
        windows::Win32::System::Com::CoCreateInstance(
            &CLSID_TF_CategoryMgr,
            None::<&IUnknown>,
            windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
        )
    }
    .ok()?;
    let input = unsafe { manager.RegisterGUID(&GUID_DISPLAY_ATTR_INPUT.to_windows()) }.ok()?;
    let selected =
        unsafe { manager.RegisterGUID(&GUID_DISPLAY_ATTR_SELECTED.to_windows()) }.ok()?;
    let ambiguous =
        unsafe { manager.RegisterGUID(&GUID_DISPLAY_ATTR_AMBIGUOUS.to_windows()) }.ok()?;
    Some(DisplayAtoms {
        input,
        selected,
        ambiguous,
    })
}
