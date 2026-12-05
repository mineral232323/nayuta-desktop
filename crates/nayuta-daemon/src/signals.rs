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

#[cfg(not(unix))]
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
