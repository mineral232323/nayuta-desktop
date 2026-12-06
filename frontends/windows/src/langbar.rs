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

use windows::core::{implement, w, BSTR, Error, Interface, PCWSTR, Ref, Result, GUID};
use windows::Win32::Foundation::{COLORREF, E_INVALIDARG, POINT, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, GdiFlush, SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_SEMIBOLD, HBITMAP,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON, SM_CYSMICON,
};
use windows::Win32::UI::TextServices::{
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemSink,
    ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl, TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT,
    TF_LBI_ICON, TF_LBI_STATUS, TF_LBI_STATUS_BTN_TOGGLED, TF_LBI_STYLE_BTN_BUTTON,
    TF_LBI_STYLE_SHOWNINTRAY, TF_LBI_TEXT, TfLBIClick,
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

/// Notifies the advised language-bar sink that the item's icon, text, and toggle state changed.
pub fn notify_update(sinks: Option<&SinkSlot>) {
    let Some(sinks) = sinks else {
        return;
    };
    let sink = sinks.borrow().clone();
    if let Some(sink) = sink {
        if let Err(error) = unsafe { sink.OnUpdate(TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_STATUS) } {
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
            dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_SHOWNINTRAY,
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
        // Windows 10/11's taskbar input indicator ignores `GetText()` for the tray glyph and only
        // paints the `HICON` returned here. Per TSF rules the caller destroys the returned handle,
        // so every call creates a fresh icon.
        let open = (self.actions.is_open)();
        Ok(render_mode_icon(open).unwrap_or_default())
    }

    fn GetText(&self) -> Result<BSTR> {
        Ok(BSTR::from(if (self.actions.is_open)() {
            "あ"
        } else {
            "A"
        }))
    }
}

/// Whether the Windows taskbar uses the light theme (`SystemUsesLightTheme == 1`).
fn system_uses_light_theme() -> bool {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && value != 0
}

/// Renders `"あ"` or `"A"` as a 32-bit premultiplied-alpha `HICON` for the taskbar indicator.
fn render_mode_icon(open: bool) -> Option<HICON> {
    let width = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let height = unsafe { GetSystemMetrics(SM_CYSMICON) }.max(16);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative height creates a top-down DIB matching screen coordinates.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }

    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let color_bmp =
        match unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) } {
            Ok(bmp) if !bmp.is_invalid() && !bits_ptr.is_null() => bmp,
            _ => {
                unsafe {
                    let _ = DeleteDC(dc);
                }
                return None;
            }
        };

    let pixel_count = (width as usize).saturating_mul(height as usize);
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), pixel_count) };
    pixels.fill(0);

    let old_bmp = unsafe { SelectObject(dc, color_bmp.into()) };
    let font_height = -((height * 9 / 10).max(12));
    let font_face: PCWSTR = w!("Yu Gothic UI");
    let font = unsafe {
        CreateFontW(
            font_height,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            font_face,
        )
    };
    let old_font = if !font.is_invalid() {
        Some(unsafe { SelectObject(dc, font.into()) })
    } else {
        None
    };

    unsafe {
        SetBkMode(dc, TRANSPARENT);
        // Draw pure white on black so grayscale coverage becomes the alpha channel below.
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
    }
    let mut text = to_utf16(if open { "あ" } else { "A" });
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    unsafe {
        DrawTextW(
            dc,
            &mut text,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        let _ = GdiFlush();
    }

    if let Some(prev) = old_font {
        unsafe {
            SelectObject(dc, prev);
        }
    }
    if !font.is_invalid() {
        unsafe {
            let _ = DeleteObject(font.into());
        }
    }
    unsafe {
        SelectObject(dc, old_bmp);
        let _ = DeleteDC(dc);
    }

    let (fg_r, fg_g, fg_b): (u32, u32, u32) = if system_uses_light_theme() {
        (0x1A, 0x1A, 0x1A)
    } else {
        (0xF5, 0xF5, 0xF5)
    };
    for px in pixels.iter_mut() {
        let r = (*px >> 16) & 0xFF;
        let g = (*px >> 8) & 0xFF;
        let b = *px & 0xFF;
        let alpha = (r + g + b) / 3;
        if alpha == 0 {
            *px = 0;
        } else {
            let out_r = (fg_r * alpha) / 255;
            let out_g = (fg_g * alpha) / 255;
            let out_b = (fg_b * alpha) / 255;
            *px = (alpha << 24) | (out_r << 16) | (out_g << 8) | out_b;
        }
    }

    // Word-aligned 1bpp zeroed mask so Windows uses the 32bpp alpha channel in `hbmColor`.
    let mask_stride = (width as usize).div_ceil(16) * 2;
    let mask_bits = vec![0u8; mask_stride * height as usize];
    let mask_bmp = unsafe {
        CreateBitmap(
            width,
            height,
            1,
            1,
            Some(mask_bits.as_ptr().cast::<core::ffi::c_void>()),
        )
    };
    let icon = if !mask_bmp.is_invalid() {
        let info = ICONINFO {
            fIcon: TRUE,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        unsafe { CreateIconIndirect(&info) }.ok()
    } else {
        None
    };

    if !mask_bmp.is_invalid() {
        unsafe {
            let _ = DeleteObject(mask_bmp.into());
        }
    }
    unsafe {
        let _ = DeleteObject(color_bmp.into());
    }
    icon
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
