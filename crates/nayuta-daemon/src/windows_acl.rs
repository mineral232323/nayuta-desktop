//! Windows Named Pipe security descriptor for AppContainer / UWP compatibility.
//!
//! Windows 10/11 apps such as Notepad, Edge, Settings, and Windows Terminal run inside
//! AppContainer sandboxes. A default Named Pipe created by a desktop process rejects those
//! clients with `ERROR_ACCESS_DENIED`. Granting R/W to `ALL APPLICATION PACKAGES` (`AC`,
//! `S-1-15-2-1`) and `ALL RESTRICTED APPLICATION PACKAGES` (`S-1-15-2-2`) plus a Low Mandatory
//! Integrity label (`S:(ML;;NW;;;LW)`) lets every desktop and sandboxed app talk to
//! `nayuta-daemon`.

/// Full SDDL with DACL + Low Mandatory Integrity label (`ML;;NW;;;LW`).
pub const APPCONTAINER_PIPE_SDDL: &str =
    "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)S:(ML;;NW;;;LW)";

/// Fallback DACL-only SDDL (used if setting a SACL is ever denied by local policy).
pub const APPCONTAINER_PIPE_SDDL_DACL_ONLY: &str =
    "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)";

#[cfg(windows)]
pub fn appcontainer_security_descriptor(
) -> std::io::Result<interprocess::os::windows::security_descriptor::SecurityDescriptor> {
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;

    let full = U16CString::from_str(APPCONTAINER_PIPE_SDDL)
        .expect("static SDDL string has no interior NUL");
    match SecurityDescriptor::deserialize(&full) {
        Ok(sd) => Ok(sd),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to build SACL security descriptor; falling back to DACL-only AppContainer ACL"
            );
            let dacl_only = U16CString::from_str(APPCONTAINER_PIPE_SDDL_DACL_ONLY)
                .expect("static SDDL string has no interior NUL");
            SecurityDescriptor::deserialize(&dacl_only)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sddl_grants_appcontainer_and_low_integrity() {
        assert!(APPCONTAINER_PIPE_SDDL.contains("(A;;GA;;;OW)"));
        assert!(APPCONTAINER_PIPE_SDDL.contains("(A;;GRGW;;;AC)"));
        assert!(APPCONTAINER_PIPE_SDDL.contains("(A;;GRGW;;;S-1-15-2-2)"));
        assert!(APPCONTAINER_PIPE_SDDL.contains("S:(ML;;NW;;;LW)"));
        assert!(!APPCONTAINER_PIPE_SDDL_DACL_ONLY.contains("S:("));
    }
}
