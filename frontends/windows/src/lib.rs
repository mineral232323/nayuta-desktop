//! # nayuta-tsf
//!
//! Windows Text Services Framework (TSF) text service (`nayuta_tsf.dll`) for Nayuta IME.
//!
//! The DLL is a pure-Rust COM server: Windows loads it into every application that activates the
//! Nayuta Japanese input profile, so it must never panic across a COM or DLL boundary and must
//! never block the host application's UI thread. All daemon traffic goes through
//! [`client::TsfClient`], which passes keys through untouched whenever `nayuta-daemon.exe` is
//! unreachable.
//!
//! OS-independent logic (key routing, UTF-16 span layout, candidate geometry, GUIDs) lives in
//! modules that also compile and unit-test on Linux; everything that touches TSF or Win32 is gated
//! behind `#[cfg(windows)]`.

#![deny(missing_debug_implementations)]

pub mod app_filter;
pub mod client;
pub mod guids;
pub mod keymap_cache;
pub mod keys;
pub mod layout;
pub mod text;

#[cfg(windows)]
pub mod candidate_window;
#[cfg(windows)]
pub mod display_attr;
#[cfg(windows)]
pub mod edit_session;
#[cfg(windows)]
pub mod langbar;
#[cfg(windows)]
pub mod log;
#[cfg(windows)]
pub mod register;
#[cfg(windows)]
pub mod timer;
#[cfg(windows)]
pub mod tsf;

#[cfg(windows)]
mod exports {
    //! C ABI entry points Windows expects from a TSF in-process COM server.

    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

    use windows::core::{Interface, BOOL, GUID, HRESULT};
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, E_POINTER, E_UNEXPECTED, HMODULE, S_FALSE, S_OK, TRUE,
    };
    use windows::Win32::System::Com::IClassFactory;
    use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
    use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

    use crate::guids::CLSID_NAYUTA_TEXT_SERVICE;
    use crate::tsf::ClassFactory;

    /// Handle of this DLL, captured in `DllMain`; `0` until then.
    static MODULE_HANDLE: AtomicIsize = AtomicIsize::new(0);

    /// Number of live COM objects and outstanding server locks held by this DLL.
    static DLL_REF_COUNT: AtomicU32 = AtomicU32::new(0);

    /// Handle of this DLL, once `DllMain` ran.
    pub fn module_handle() -> Option<HMODULE> {
        let raw = MODULE_HANDLE.load(Ordering::Acquire);
        (raw != 0).then_some(HMODULE(raw as *mut core::ffi::c_void))
    }

    /// One more live object (or server lock) owns the DLL.
    pub fn add_ref() {
        DLL_REF_COUNT.fetch_add(1, Ordering::AcqRel);
    }

    /// One live object (or server lock) was released.
    pub fn release_ref() {
        DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
    }

    /// Live objects plus server locks; `0` means `DllCanUnloadNow` may report `S_OK`.
    pub fn ref_count() -> u32 {
        DLL_REF_COUNT.load(Ordering::Acquire)
    }

    /// Runs `body`, converting a panic into `E_UNEXPECTED` so no unwind crosses the DLL boundary.
    fn guarded(body: impl FnOnce() -> HRESULT) -> HRESULT {
        match catch_unwind(AssertUnwindSafe(body)) {
            Ok(result) => result,
            Err(_) => {
                tracing::error!("panic caught at a nayuta_tsf DLL export boundary");
                E_UNEXPECTED
            }
        }
    }

    #[no_mangle]
    pub extern "system" fn DllMain(
        hmodule: HMODULE,
        reason: u32,
        _reserved: *mut core::ffi::c_void,
    ) -> BOOL {
        if reason == DLL_PROCESS_ATTACH {
            MODULE_HANDLE.store(hmodule.0 as isize, Ordering::Release);
            // The service has no thread-local state, so skip per-thread notifications.
            unsafe {
                let _ = DisableThreadLibraryCalls(hmodule);
            }
        }
        TRUE
    }

    #[no_mangle]
    pub unsafe extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> HRESULT {
        guarded(|| {
            // Install the file/debugger logger here rather than in `DllMain`: the loader lock is
            // held there, and opening a file under it can deadlock the host process.
            crate::log::init();
            if rclsid.is_null() || riid.is_null() || ppv.is_null() {
                return E_POINTER;
            }
            unsafe { *ppv = std::ptr::null_mut() };
            if unsafe { *rclsid } != CLSID_NAYUTA_TEXT_SERVICE.to_windows() {
                return CLASS_E_CLASSNOTAVAILABLE;
            }
            let factory: IClassFactory = ClassFactory::new().into();
            unsafe { factory.query(riid, ppv) }
        })
    }

    #[no_mangle]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        if ref_count() == 0 {
            S_OK
        } else {
            S_FALSE
        }
    }

    #[no_mangle]
    pub extern "system" fn DllRegisterServer() -> HRESULT {
        guarded(|| {
            let Some(module) = module_handle() else {
                return E_UNEXPECTED;
            };
            match crate::register::register_server(module) {
                Ok(()) => S_OK,
                Err(error) => {
                    tracing::error!(%error, "DllRegisterServer failed");
                    error.code()
                }
            }
        })
    }

    #[no_mangle]
    pub extern "system" fn DllUnregisterServer() -> HRESULT {
        guarded(|| match crate::register::unregister_server() {
            Ok(()) => S_OK,
            Err(error) => {
                tracing::error!(%error, "DllUnregisterServer failed");
                error.code()
            }
        })
    }
}

#[cfg(windows)]
pub use exports::{add_ref, module_handle, ref_count, release_ref};
