//! Win32 candidate popup for the TSF text service.
//!
//! The window is a `WS_POPUP` tool window created with `WS_EX_NOACTIVATE`, shown with
//! `SW_SHOWNOACTIVATE`, and it answers `WM_MOUSEACTIVATE` with `MA_NOACTIVATE`: clicking a candidate
//! must never take focus away from the application being typed into.
//!
//! State is kept in a thread-local map keyed by `HWND`, because TSF runs the service on a single
//! STA thread and each candidate window lives only as long as its composition.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::Once;

use nayuta_proto::CandidateList;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, FrameRect,
    GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, SelectObject,
    SetBkMode, SetTextColor, TextOutW, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadCursorW, RegisterClassW, SetWindowPos,
    ShowWindow, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
    SW_SHOWNOACTIVATE, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::layout::{self, CandidateLayout};
use crate::text::to_utf16;

/// Window class name, visible in tools such as Spy++.
const CLASS_NAME: PCWSTR = w!("NayutaCandidateWindow");

/// Warm monochrome palette shared with `nayuta-settings` (`0x00BBGGRR`).
const COLOR_BACKGROUND: COLORREF = COLORREF(0x00FF_FFFF); // #FFFFFF
const COLOR_BORDER: COLORREF = COLORREF(0x00DF_E4E6); // #E6E4DF
const COLOR_TEXT: COLORREF = COLORREF(0x001E_1D1C); // #1C1D1E
const COLOR_SELECTED_BACKGROUND: COLORREF = COLORREF(0x0018_1818); // #181818
const COLOR_SELECTED_TEXT: COLORREF = COLORREF(0x00FF_FFFF); // #FFFFFF
const COLOR_LABEL: COLORREF = COLORREF(0x009A_9A9A); // #9A9A9A
const COLOR_AUX: COLORREF = COLORREF(0x006E_6E6E); // #6E6E6E

/// Font family used for candidates, matching the settings application.
const FONT_FAMILY: PCWSTR = w!("Yu Gothic UI");

/// Per-window state: the candidates being shown and the click callback.
struct WindowState {
    list: CandidateList,
    aux_text: Option<String>,
    layout: CandidateLayout,
    dpi: u32,
    on_select: Option<Rc<dyn Fn(usize)>>,
}

thread_local! {
    /// Window state per `HWND`, on the TSF STA thread that created the windows.
    static WINDOWS: RefCell<HashMap<isize, Rc<RefCell<WindowState>>>> =
        RefCell::new(HashMap::new());
}

fn state_for(hwnd: HWND) -> Option<Rc<RefCell<WindowState>>> {
    WINDOWS.with(|windows| windows.borrow().get(&(hwnd.0 as isize)).cloned())
}

/// Registers the window class exactly once per process.
fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Some(module) = crate::module_handle() else {
            return;
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: CLASS_NAME,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            tracing::error!("failed to register the NayutaCandidateWindow class");
        }
    });
}

/// The candidate popup window.
pub struct CandidateWindow {
    hwnd: HWND,
    visible: bool,
}

impl fmt::Debug for CandidateWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateWindow")
            .field("hwnd", &self.hwnd)
            .field("visible", &self.visible)
            .finish()
    }
}

impl CandidateWindow {
    /// Creates the hidden popup window, or `None` when Win32 refuses to create it.
    pub fn new() -> Option<Self> {
        register_class();
        let module = crate::module_handle()?;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!("Nayuta candidates"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .ok()?;
        tracing::debug!("candidate window created");
        Some(CandidateWindow {
            hwnd,
            visible: false,
        })
    }

    /// The window handle, mostly useful for logging.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Whether the popup is currently on screen.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Shows `list` anchored at `caret`, clamped to the monitor work area.
    pub fn show(
        &mut self,
        list: &CandidateList,
        aux_text: Option<&str>,
        caret: RECT,
        on_select: Rc<dyn Fn(usize)>,
    ) {
        if list.items.is_empty() {
            self.hide();
            return;
        }
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        let caret_rect = layout::Rect {
            left: caret.left,
            top: caret.top,
            right: caret.right,
            bottom: caret.bottom,
        };
        let work_area = work_area_for(caret_rect);
        let computed = layout::compute_layout(list, aux_text, caret_rect, work_area, dpi);
        let state = Rc::new(RefCell::new(WindowState {
            list: list.clone(),
            aux_text: aux_text.map(str::to_string),
            layout: computed,
            dpi,
            on_select: Some(on_select),
        }));
        WINDOWS.with(|windows| {
            windows
                .borrow_mut()
                .insert(self.hwnd.0 as isize, Rc::clone(&state));
        });
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                computed.window.left,
                computed.window.top,
                computed.window.width().max(1),
                computed.window.height().max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(self.hwnd);
        }
        self.visible = true;
    }

    /// Hides the popup and forgets its state.
    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        WINDOWS.with(|windows| {
            windows.borrow_mut().remove(&(self.hwnd.0 as isize));
        });
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.visible = false;
    }

    /// Destroys the popup; the handle is invalid afterwards.
    pub fn destroy(&mut self) {
        self.hide();
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        self.hwnd = HWND(std::ptr::null_mut());
    }
}

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Monitor work area around `caret`, falling back to a 1080p rectangle.
fn work_area_for(caret: layout::Rect) -> layout::Rect {
    let point = POINT {
        x: caret.left,
        y: caret.bottom,
    };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return layout::Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        layout::Rect {
            left: info.rcWork.left,
            top: info.rcWork.top,
            right: info.rcWork.right,
            bottom: info.rcWork.bottom,
        }
    } else {
        layout::Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }
}

fn scaled(px: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(96) as i32;
    (px * dpi + 48) / 96
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            let mut paint = Default::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            if let Some(state) = state_for(hwnd) {
                let state = state.borrow();
                paint_window(hdc, &state);
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            // Copy the callback out first: it runs TSF code that may hide this window.
            let callback = state_for(hwnd).and_then(|state| {
                let state = state.borrow();
                let y = ((lparam.0 as u32) >> 16) as u16 as i16 as i32;
                let index = layout::hit_test_row(state.layout, y)?;
                let callback = state.on_select.as_ref()?;
                Some((Rc::clone(callback), index))
            });
            if let Some((callback, index)) = callback {
                callback(index);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn paint_window(hdc: HDC, state: &WindowState) {
    let window = state.layout.window;
    let width = window.width().max(1);
    let height = window.height().max(1);
    let dpi = state.dpi.max(96);

    let font = unsafe {
        CreateFontW(
            -scaled(15, dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            FONT_FAMILY,
        )
    };
    let bold_font = unsafe {
        CreateFontW(
            -scaled(15, dpi),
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
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            FONT_FAMILY,
        )
    };
    let background = unsafe { CreateSolidBrush(COLOR_BACKGROUND) };
    let border = unsafe { CreateSolidBrush(COLOR_BORDER) };
    let selected = unsafe { CreateSolidBrush(COLOR_SELECTED_BACKGROUND) };

    unsafe {
        let client = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let _ = FillRect(hdc, &client, background);
        let _ = SetBkMode(hdc, TRANSPARENT);
        let previous = SelectObject(hdc, HGDIOBJ(font.0));

        let padding = state.layout.padding;
        let row_height = state.layout.row_height;
        for row in 0..state.layout.visible_count {
            let index = state.layout.page_start + row;
            let Some(item) = state.list.items.get(index) else {
                continue;
            };
            let top = padding + row as i32 * row_height;
            let is_selected = index == state.list.cursor;
            let text_color = if is_selected {
                let row_rect = RECT {
                    left: 1,
                    top,
                    right: width - 1,
                    bottom: top + row_height,
                };
                let _ = FillRect(hdc, &row_rect, selected);
                COLOR_SELECTED_TEXT
            } else {
                COLOR_TEXT
            };

            let text_top = top + (row_height - scaled(15, dpi)) / 2;
            let mut x = padding + scaled(4, dpi);
            let label = format!("{}", row + 1);
            x += draw_text(hdc, x, text_top, &label, COLOR_LABEL);
            x += scaled(8, dpi);

            let _ = SelectObject(hdc, HGDIOBJ(if is_selected { bold_font.0 } else { font.0 }));
            x += draw_text(hdc, x, text_top, &item.surface, text_color);
            if let Some(annotation) = &item.annotation {
                x += scaled(8, dpi);
                draw_text(hdc, x, text_top, annotation, COLOR_AUX);
            }
            let _ = SelectObject(hdc, HGDIOBJ(font.0));
        }

        if let Some(aux_text) = &state.aux_text {
            let aux_top = padding + state.layout.visible_count as i32 * row_height;
            draw_text(hdc, padding + scaled(4, dpi), aux_top, aux_text, COLOR_AUX);
        }

        let _ = FrameRect(hdc, &client, border);
        SelectObject(hdc, previous);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(bold_font.0));
        let _ = DeleteObject(HGDIOBJ(background.0));
        let _ = DeleteObject(HGDIOBJ(border.0));
        let _ = DeleteObject(HGDIOBJ(selected.0));
    }
}

/// Draws `text` at `(x, y)` in `color` and returns its advance width in pixels.
fn draw_text(hdc: HDC, x: i32, y: i32, text: &str, color: COLORREF) -> i32 {
    let units = to_utf16(text);
    if units.is_empty() {
        return 0;
    }
    let mut size = SIZE::default();
    unsafe {
        let _ = SetTextColor(hdc, color);
        let _ = GetTextExtentPoint32W(hdc, &units, &mut size);
        let _ = TextOutW(hdc, x, y, &units);
    }
    size.cx
}
