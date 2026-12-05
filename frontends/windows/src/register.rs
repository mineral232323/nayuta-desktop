//! COM / TSF registration for `nayuta_tsf.dll`.
//!
//! `DllRegisterServer` (invoked by `regsvr32`) must publish three things:
//!
//! 1. the in-process COM class under `HKCR\CLSID\{...}` with its `InprocServer32` path,
//! 2. the Japanese input processor profile, so the service appears in the Windows language list,
//! 3. the TIP categories, including `GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT`, without which the service
//!    is silently unavailable to UWP hosts and AppContainer processes such as Notepad and Edge.

use windows::core::{w, Error, Result, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, E_FAIL, HMODULE, WIN32_ERROR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CLASSES_ROOT,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED, GUID_TFCAT_TIP_KEYBOARD,
};

use crate::guids::{CLSID_NAYUTA_TEXT_SERVICE, GUID_NAYUTA_PROFILE, LANGID_JAPANESE};
use crate::text::{to_utf16, to_utf16_nul};

/// Description of the COM class, shown by TSF tooling.
pub const CLASS_DESCRIPTION: &str = "Nayuta Japanese IME";

/// Language-list description of the input profile.
pub const PROFILE_DESCRIPTION: &str = "Nayuta";

/// TIP categories the service registers under.
///
/// `IMMERSIVESUPPORT` is what makes the service visible to UWP and AppContainer hosts; without it
/// Notepad, Edge and every WinUI application cannot use Nayuta.
const CATEGORIES: [GUID; 5] = [
    GUID_TFCAT_TIP_KEYBOARD,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
];

/// Full path of this DLL, resolved from the handle captured in `DllMain`.
pub fn module_path(module: HMODULE) -> Option<String> {
    let mut buffer = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Registry key of the COM class.
fn class_key() -> String {
    format!("CLSID\\{}", CLSID_NAYUTA_TEXT_SERVICE.to_registry_string())
}

fn win32(error: WIN32_ERROR) -> Result<()> {
    if error == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(Error::from_hresult(HRESULT::from_win32(error.0)))
    }
}

fn create_key(path: &str) -> Result<HKEY> {
    let path = to_utf16_nul(path);
    let mut key = HKEY::default();
    win32(unsafe {
        RegCreateKeyExW(
            HKEY_CLASSES_ROOT,
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    })?;
    Ok(key)
}

fn set_string(key: HKEY, name: PCWSTR, value: &str) -> Result<()> {
    let units = to_utf16_nul(value);
    let bytes = unsafe { std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), units.len() * 2) };
    win32(unsafe { RegSetValueExW(key, name, None, REG_SZ, Some(bytes)) })
}

fn write_class(dll_path: &str) -> Result<()> {
    let key = create_key(&class_key())?;
    let described = set_string(key, PCWSTR::null(), CLASS_DESCRIPTION);
    let _ = unsafe { RegCloseKey(key) };
    described?;

    let inproc = create_key(&format!("{}\\InprocServer32", class_key()))?;
    let result = set_string(inproc, PCWSTR::null(), dll_path).and_then(|()| {
        // TSF objects live on the host's UI thread; the service never marshals cross-apartment.
        set_string(inproc, w!("ThreadingModel"), "Apartment")
    });
    let _ = unsafe { RegCloseKey(inproc) };
    result
}

fn remove_class() -> Result<()> {
    let path = to_utf16_nul(&class_key());
    win32(unsafe { RegDeleteTreeW(HKEY_CLASSES_ROOT, PCWSTR(path.as_ptr())) })
}

fn category_manager() -> Result<ITfCategoryMgr> {
    unsafe {
        CoCreateInstance(
            &CLSID_TF_CategoryMgr,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
    }
}

fn profile_manager() -> Result<ITfInputProcessorProfileMgr> {
    unsafe {
        CoCreateInstance(
            &CLSID_TF_InputProcessorProfiles,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
    }
}

fn register_profile(dll_path: &str) -> Result<()> {
    let manager = profile_manager()?;
    let clsid = CLSID_NAYUTA_TEXT_SERVICE.to_windows();
    let profile = GUID_NAYUTA_PROFILE.to_windows();
    let description = to_utf16(PROFILE_DESCRIPTION);
    let icon_file = to_utf16(dll_path);
    unsafe {
        manager.RegisterProfile(
            &clsid,
            LANGID_JAPANESE,
            &profile,
            &description,
            &icon_file,
            0,
            HKL(std::ptr::null_mut()),
            0,
            true,
            0,
        )
    }
}

fn unregister_profile() -> Result<()> {
    let manager = profile_manager()?;
    let clsid = CLSID_NAYUTA_TEXT_SERVICE.to_windows();
    let profile = GUID_NAYUTA_PROFILE.to_windows();
    unsafe { manager.UnregisterProfile(&clsid, LANGID_JAPANESE, &profile, 0) }
}

fn register_categories() -> Result<()> {
    let manager = category_manager()?;
    let clsid = CLSID_NAYUTA_TEXT_SERVICE.to_windows();
    for category in CATEGORIES {
        unsafe { manager.RegisterCategory(&clsid, &category, &clsid) }?;
    }
    Ok(())
}

fn unregister_categories() -> Result<()> {
    let manager = category_manager()?;
    let clsid = CLSID_NAYUTA_TEXT_SERVICE.to_windows();
    for category in CATEGORIES {
        // A stale entry must not stop the remaining categories from being removed.
        let _ = unsafe { manager.UnregisterCategory(&clsid, &category, &clsid) };
    }
    Ok(())
}

/// Publishes the COM class, the input profile and the TIP categories.
pub fn register_server(module: HMODULE) -> Result<()> {
    let dll_path = module_path(module).ok_or_else(|| Error::from_hresult(E_FAIL))?;
    let com = ComScope::new();
    write_class(&dll_path)?;
    let result = register_categories().and_then(|()| register_profile(&dll_path));
    if result.is_err() {
        // Never leave a half-registered service behind.
        let _ = unregister_profile();
        let _ = unregister_categories();
        let _ = remove_class();
    }
    drop(com);
    result
}

/// Removes the profile, the categories and the COM class.
pub fn unregister_server() -> Result<()> {
    let com = ComScope::new();
    let _ = unregister_categories();
    let _ = unregister_profile();
    let result = remove_class();
    drop(com);
    result
}

/// Keeps COM initialized for the duration of the registration work.
#[derive(Debug)]
struct ComScope {
    initialized: bool,
}

impl ComScope {
    fn new() -> Self {
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        ComScope {
            initialized: result.is_ok(),
        }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}
