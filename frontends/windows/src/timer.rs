//! One-shot live-conversion timer for the TSF text service.
//!
//! `nayuta-daemon` asks the frontend to fire `TriggerLiveConvert` after a short delay. The timer is a
//! hidden `HWND_MESSAGE` window on the TSF STA thread, so `WM_TIMER` delivers the callback on that
//! same thread and the callback can open an edit session directly, with no cross-apartment COM
//! marshalling.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, RegisterClassW, SetTimer,
    HWND_MESSAGE, WM_TIMER, WNDCLASSW,
};

/// Window class name of the timer window.
const CLASS_NAME: PCWSTR = w!("NayutaLiveTimerWindow");

/// Win32 timer identifier; the window only ever owns one timer.
const TIMER_ID: usize = 1;

thread_local! {
    /// Callback per timer window, on the STA thread that created it.
    static CALLBACKS: RefCell<HashMap<isize, Rc<dyn Fn()>>> = RefCell::new(HashMap::new());
}

/// Registers the timer window class exactly once per process.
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
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            tracing::error!("failed to register the NayutaLiveTimerWindow class");
        }
    });
}

/// One-shot timer delivering `on_fire` on the creating STA thread.
pub struct LiveTimer {
    hwnd: HWND,
    armed: bool,
}

impl fmt::Debug for LiveTimer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveTimer")
            .field("hwnd", &self.hwnd)
            .field("armed", &self.armed)
            .finish()
    }
}

impl LiveTimer {
    /// Creates the hidden timer window invoking `on_fire` whenever a timer expires.
    pub fn new(on_fire: Rc<dyn Fn()>) -> Option<Self> {
        register_class();
        let module = crate::module_handle()?;
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                w!("Nayuta live timer"),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .ok()?;
        CALLBACKS.with(|callbacks| {
            callbacks.borrow_mut().insert(hwnd.0 as isize, on_fire);
        });
        Some(LiveTimer { hwnd, armed: false })
    }

    /// The timer window handle, mostly useful for logging.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Whether a timer is currently pending.
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Arms the one-shot timer, replacing any pending timer.
    pub fn arm(&mut self, after_ms: u32) {
        self.disarm();
        if unsafe { SetTimer(Some(self.hwnd), TIMER_ID, after_ms.max(1), None) } == 0 {
            tracing::debug!("SetTimer failed; live conversion stays key-driven");
            return;
        }
        self.armed = true;
    }

    /// Cancels the pending timer, if any.
    pub fn disarm(&mut self) {
        if !self.armed {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ID);
        }
        self.armed = false;
    }

    /// Destroys the timer window.
    pub fn destroy(&mut self) {
        self.disarm();
        if self.hwnd.0.is_null() {
            return;
        }
        CALLBACKS.with(|callbacks| {
            callbacks.borrow_mut().remove(&(self.hwnd.0 as isize));
        });
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        self.hwnd = HWND(std::ptr::null_mut());
    }
}

impl Drop for LiveTimer {
    fn drop(&mut self) {
        self.destroy();
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_TIMER {
        // One shot: kill the timer before running the callback so a slow callback cannot re-enter.
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ID);
        }
        let callback =
            CALLBACKS.with(|callbacks| callbacks.borrow().get(&(hwnd.0 as isize)).cloned());
        if let Some(callback) = callback {
            callback();
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
