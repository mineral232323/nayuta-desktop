//! SIGINT / SIGTERM handling for the daemon.
//!
//! The handler only sets a flag; the accept loop polls it and shuts down cleanly (removing the
//! socket file on Unix).

use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
pub fn install_signal_handlers() -> std::io::Result<()> {
    extern "C" fn on_signal(_signal: libc::c_int) {
        // Only an atomic store: async-signal-safe.
        STOP.store(true, Ordering::SeqCst);
    }

    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = libc::SA_RESTART;
        for signal in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn install_signal_handlers() -> std::io::Result<()> {
    use windows_sys::Win32::System::Console::{
        SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT,
        CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };

    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> i32 {
        if matches!(
            ctrl_type,
            CTRL_C_EVENT
                | CTRL_BREAK_EVENT
                | CTRL_CLOSE_EVENT
                | CTRL_LOGOFF_EVENT
                | CTRL_SHUTDOWN_EVENT
        ) {
            STOP.store(true, Ordering::SeqCst);
            1
        } else {
            0
        }
    }

    if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn install_signal_handlers() -> std::io::Result<()> {
    Ok(())
}

/// Whether SIGINT/SIGTERM was received.
pub fn stop_requested() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Clears the flag (tests that install handlers repeatedly).
pub fn reset_signal_flag() {
    STOP.store(false, Ordering::SeqCst);
}
