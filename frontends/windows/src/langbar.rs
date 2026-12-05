//! Taskbar / language-bar button for the Nayuta text service.
//!
//! The button implements [`ITfLangBarItemButton`], whose item GUID is [`GUID_LBI_INPUTMODE`], so
//! Windows 10/11 shows it in the taskbar input indicator with the rest of the input modes. Text is
//! "あ" while Japanese input is on and "A" while it is off; a right-click opens the TSF item menu
//! built in [`ITfLangBarItemButton_Impl::InitMenu`].
//!
//! The button also implements [`ITfSource`]: TSF hands the item an [`ITfLangBarItemSink`] through
//! `AdviseSink`, and the text service calls [`notify_update`] after a mode change so the indicator
//! repaints. All callbacks are stored as plain `Rc<dyn Fn>` — the object lives on the TSF STA
//! thread, exactly like the service that owns it.

// COM vtable methods are safe Rust functions receiving raw pointers from the TSF runtime.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use windows::core::{implement, BSTR, Error, Interface, Ref, Result, GUID};
use windows::Win32::Foundation::{E_INVALIDARG, POINT, RECT};
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::Win32::UI::TextServices::{
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemSink,
    ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl,
    TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT, TF_LBI_STATUS, TF_LBI_STATUS_BTN_TOGGLED,
    TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_SHOWNINTRAY, TF_LBI_STYLE_TEXTCOLORICON, TF_LBI_TEXT,
    TfLBIClick,
};

use crate::guids::CLSID_NAYUTA_TEXT_SERVICE;
use crate::text::to_utf16;

/// Item GUID Windows uses for input-mode buttons in the taskbar input indicator. This is what
/// makes the button show as "あ"/"A" instead of a generic tool button.
pub const GUID_LBI_INPUTMODE: GUID =
    GUID::from_u128(0x2c77a81e_41cc_4178_a3a7_5f8a987568e6);

/// Menu identifier of the Japanese / alphanumeric toggle item.
pub const MENU_TOGGLE: u32 = 1;
/// Menu identifier of "設定を開く..." (open the settings window).
pub const MENU_OPEN_SETTINGS: u32 = 2;
/// Menu identifier of "デーモンを再起動" (restart the daemon).
pub const MENU_RESTART_DAEMON: u32 = 3;

/// Menu flags from `tf_langbarmenuf.h`, re-exported here so the numbers read as intent.
const TF_LBMENUF_CHECKED: u32 = 1;
const TF_LBMENUF_SEPARATOR: u32 = 4;

/// Description shown by TSF tooling and in the item's accessibility name.
const DESCRIPTION: &str = "Nayuta";

/// Tooltip shown when the pointer hovers over the button.
const TOOLTIP: &str = "Nayuta IME (右クリックでメニュー)";

/// The [`ITfLangBarItemSink`] TSF advised on the button, shared with the text service.
pub type SinkSlot = Rc<RefCell<Option<ITfLangBarItemSink>>>;

/// Callbacks the button invokes for its menu items and left click.
pub struct LangBarActions {
    /// Current Japanese-input state; drives the "あ"/"A" text and the checked menu entry.
    pub is_open: Rc<dyn Fn() -> bool>,
    /// Toggle Japanese / alphanumeric mode.
    pub toggle: Rc<dyn Fn()>,
    /// Launch `nayuta-settings.exe`.
    pub open_settings: Rc<dyn Fn()>,
    /// Gracefully restart `nayuta-daemon.exe`.
    pub restart_daemon: Rc<dyn Fn()>,
}

impl fmt::Debug for LangBarActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LangBarActions").finish_non_exhaustive()
    }
}

/// The Nayuta language-bar button.
#[implement(ITfLangBarItemButton, ITfSource)]
pub struct LangBarItem {
    sinks: SinkSlot,
    actions: LangBarActions,
}

impl fmt::Debug for LangBarItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LangBarItem").finish_non_exhaustive()
    }
}

impl LangBarItem {
    /// Button with the given callbacks and a fresh (not yet advised) sink slot.
    pub fn new(actions: LangBarActions) -> Self {
        LangBarItem {
            sinks: Rc::new(RefCell::new(None)),
            actions,
        }
    }

    /// The sink slot, so the text service can notify the item of mode changes.
    pub fn sink_slot(&self) -> SinkSlot {
        self.sinks.clone()
    }
}

/// Notifies the advised language-bar sink that the item's text and toggle state changed.
pub fn notify_update(sinks: Option<&SinkSlot>) {
    let Some(sinks) = sinks else {
        return;
    };
    let sink = sinks.borrow().clone();
    if let Some(sink) = sink {
        if let Err(error) = unsafe { sink.OnUpdate(TF_LBI_TEXT | TF_LBI_STATUS) } {
            tracing::debug!(%error, "ITfLangBarItemSink::OnUpdate failed");
        }
    }
}

impl ITfLangBarItem_Impl for LangBarItem_Impl {
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let mut info = TF_LANGBARITEMINFO {
            clsidService: CLSID_NAYUTA_TEXT_SERVICE.to_windows(),
            guidItem: GUID_LBI_INPUTMODE,
            dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_SHOWNINTRAY | TF_LBI_STYLE_TEXTCOLORICON,
            ulSort: 0,
            szDescription: [0u16; 32],
        };
        let description = to_utf16(DESCRIPTION);
        let len = description.len().min(info.szDescription.len() - 1);
        info.szDescription[..len].copy_from_slice(&description[..len]);
        unsafe { pinfo.write(info) };
        Ok(())
    }

    fn GetStatus(&self) -> Result<u32> {
        Ok(if (self.actions.is_open)() {
            TF_LBI_STATUS_BTN_TOGGLED
        } else {
            0
        })
    }

    fn Show(&self, _fshow: windows::core::BOOL) -> Result<()> {
        Ok(())
    }

    fn GetTooltipString(&self) -> Result<BSTR> {
        Ok(BSTR::from(TOOLTIP))
    }
}

impl ITfLangBarItemButton_Impl for LangBarItem_Impl {
    fn OnClick(&self, click: TfLBIClick, _pt: &POINT, _prcarea: *const RECT) -> Result<()> {
        // Left click toggles; right click opens `InitMenu`, which TSF drives itself.
        if click == TF_LBI_CLK_LEFT {
            (self.actions.toggle)();
        }
        Ok(())
    }

    fn InitMenu(&self, pmenu: Ref<'_, ITfMenu>) -> Result<()> {
        let Some(menu) = pmenu.cloned() else {
            return Ok(());
        };
        let open = (self.actions.is_open)();
        let toggle_flags = if open { TF_LBMENUF_CHECKED } else { 0 };
        add_item(&menu, MENU_TOGGLE, toggle_flags, "日本語入力 / 英数入力")?;
        add_item(&menu, 0, TF_LBMENUF_SEPARATOR, "")?;
        add_item(&menu, MENU_OPEN_SETTINGS, 0, "設定を開く...")?;
        add_item(&menu, MENU_RESTART_DAEMON, 0, "デーモンを再起動")?;
        Ok(())
    }

    fn OnMenuSelect(&self, wid: u32) -> Result<()> {
        match wid {
            MENU_TOGGLE => (self.actions.toggle)(),
            MENU_OPEN_SETTINGS => (self.actions.open_settings)(),
            MENU_RESTART_DAEMON => (self.actions.restart_daemon)(),
            _ => {}
        }
        Ok(())
    }

    fn GetIcon(&self) -> Result<HICON> {
        // The button is drawn from its text ("あ"/"A"); a nil icon means "no icon" rather than a
        // failure, so TSF falls back to `GetText`.
        Ok(HICON::default())
    }

    fn GetText(&self) -> Result<BSTR> {
        Ok(BSTR::from(if (self.actions.is_open)() {
            "あ"
        } else {
            "A"
        }))
    }
}

/// Adds one item to the TSF popup menu; no submenu is ever created.
fn add_item(menu: &ITfMenu, id: u32, flags: u32, text: &str) -> Result<()> {
    let wide = to_utf16(text);
    let mut submenu: Option<ITfMenu> = None;
    unsafe {
        menu.AddMenuItem(
            id,
            flags,
            HBITMAP::default(),
            HBITMAP::default(),
            &wide,
            &mut submenu,
        )
    }
}

impl ITfSource_Impl for LangBarItem_Impl {
    fn AdviseSink(
        &self,
        riid: *const GUID,
        punk: Ref<'_, windows::core::IUnknown>,
    ) -> Result<u32> {
        if riid.is_null() {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        if unsafe { *riid } != <ITfLangBarItemSink as Interface>::IID {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let Some(unknown) = punk.cloned() else {
            return Err(Error::from_hresult(E_INVALIDARG));
        };
        let sink: ITfLangBarItemSink = unknown.cast()?;
        *self.sinks.borrow_mut() = Some(sink);
        Ok(1)
    }

    fn UnadviseSink(&self, _dwcookie: u32) -> Result<()> {
        *self.sinks.borrow_mut() = None;
        Ok(())
    }
}

/// The button as the interfaces the text service needs to add, remove and notify it.
#[derive(Debug)]
pub struct LangBarHandle {
    /// The button itself, passed to `ITfLangBarItemMgr::AddItem` / `RemoveItem`.
    pub item: ITfLangBarItem,
    /// Sink slot for [`notify_update`].
    pub sinks: SinkSlot,
}

impl LangBarHandle {
    /// Builds the COM object for one text service instance.
    pub fn new(actions: LangBarActions) -> LangBarHandle {
        let langbar = LangBarItem::new(actions);
        let sinks = langbar.sink_slot();
        let button: ITfLangBarItemButton = windows::core::ComObject::new(langbar).into_interface();
        let item: ITfLangBarItem = button.cast().expect("ITfLangBarItemButton is an ITfLangBarItem");
        LangBarHandle { item, sinks }
    }

    /// Tells the taskbar indicator to repaint the "あ"/"A" text and toggle state.
    pub fn notify_update(&self) {
        notify_update(Some(&self.sinks));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_mode_guid_matches_the_windows_constant() {
        assert_eq!(
            GUID_LBI_INPUTMODE,
            GUID::from_u128(0x2c77a81e_41cc_4178_a3a7_5f8a987568e6)
        );
        assert_ne!(
            GUID_LBI_INPUTMODE,
            crate::guids::GUID_NAYUTA_LANGBAR_ITEM.to_windows()
        );
    }

    #[test]
    fn menu_ids_are_distinct() {
        assert_ne!(MENU_TOGGLE, MENU_OPEN_SETTINGS);
        assert_ne!(MENU_TOGGLE, MENU_RESTART_DAEMON);
        assert_ne!(MENU_OPEN_SETTINGS, MENU_RESTART_DAEMON);
    }
}
