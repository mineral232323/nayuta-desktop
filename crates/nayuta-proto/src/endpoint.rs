//! Endpoint discovery and the `interprocess::local_socket` name conversion.
//!
//! Endpoints are plain strings: an absolute filesystem path on Unix (Unix domain socket) and a
//! `\\.\pipe\...` name on Windows (named pipe). [`default_endpoint`] mirrors
//! `docs/ARCHITECTURE.md` §4 and honours `NAYUTA_SOCKET_PATH`.

use std::io;

/// Environment variable that overrides the endpoint (tests, headless E2E).
pub const SOCKET_ENV: &str = "NAYUTA_SOCKET_PATH";

/// Endpoint to use when the caller has no explicit one.
///
/// * Linux: `$XDG_RUNTIME_DIR/nayuta/daemon.sock`, else `/tmp/nayuta-<uid>/daemon.sock`.
/// * macOS: `$TMPDIR/nayuta-<uid>/daemon.sock`.
/// * Windows: `\\.\pipe\nayuta-daemon-<user>`.
///
/// `NAYUTA_SOCKET_PATH` wins everywhere when it is set and non-empty.
pub fn default_endpoint() -> String {
    if let Some(endpoint) = env_endpoint() {
        return endpoint;
    }
    platform_endpoint()
}

/// The endpoint from [`SOCKET_ENV`], when set to a non-empty value.
pub fn env_endpoint() -> Option<String> {
    let value = std::env::var_os(SOCKET_ENV)?;
    let value = value.to_string_lossy().trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// The endpoint from [`SOCKET_ENV`], falling back to [`default_endpoint`].
pub fn endpoint_from_env_or_default() -> String {
    default_endpoint()
}

#[cfg(unix)]
fn platform_endpoint() -> String {
    use std::path::PathBuf;

    let uid = unsafe { libc::getuid() };
    #[cfg(target_os = "linux")]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            if !runtime.is_empty() {
                let mut path = PathBuf::from(runtime);
                path.push("nayuta");
                path.push("daemon.sock");
                return path.to_string_lossy().into_owned();
            }
        }
        PathBuf::from(format!("/tmp/nayuta-{uid}/daemon.sock"))
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(tmp) = std::env::var_os("TMPDIR") {
            if !tmp.is_empty() {
                let mut path = PathBuf::from(tmp);
                path.push(format!("nayuta-{uid}"));
                path.push("daemon.sock");
                return path.to_string_lossy().into_owned();
            }
        }
        PathBuf::from(format!("/tmp/nayuta-{uid}/daemon.sock"))
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = uid;
        PathBuf::from(format!("/tmp/nayuta-{}/daemon.sock", std::process::id()))
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(not(unix))]
fn platform_endpoint() -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "default".to_string());
    format!(r"\\.\pipe\nayuta-daemon-{user}")
}

/// Converts an endpoint string into a local socket [`Name`](interprocess::local_socket::Name).
#[cfg(unix)]
pub fn to_name(endpoint: &str) -> io::Result<interprocess::local_socket::Name<'_>> {
    use interprocess::local_socket::{GenericFilePath, ToFsName};
    endpoint.to_fs_name::<GenericFilePath>()
}

/// Converts an endpoint string into a local socket [`Name`](interprocess::local_socket::Name).
#[cfg(not(unix))]
pub fn to_name(endpoint: &str) -> io::Result<interprocess::local_socket::Name<'_>> {
    use interprocess::local_socket::{GenericNamespaced, ToNsName};
    let name = endpoint.strip_prefix(r"\\.\pipe\").unwrap_or(endpoint);
    name.to_ns_name::<GenericNamespaced>()
}

/// Parent directory the daemon must create (with `0700` permissions) before binding, if any.
#[cfg(unix)]
pub fn endpoint_parent_dir(endpoint: &str) -> Option<std::path::PathBuf> {
    std::path::Path::new(endpoint).parent().map(|p| p.to_path_buf())
}

/// Named pipes on Windows do not have a filesystem parent directory.
#[cfg(not(unix))]
pub fn endpoint_parent_dir(_endpoint: &str) -> Option<std::path::PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_endpoint_is_absolute_or_a_pipe_name() {
        let endpoint = default_endpoint();
        assert!(!endpoint.is_empty());
        #[cfg(unix)]
        {
            assert!(endpoint.starts_with('/'), "not absolute: {endpoint}");
            assert!(endpoint.ends_with("daemon.sock"));
        }
        #[cfg(not(unix))]
        {
            assert!(endpoint.starts_with(r"\\.\pipe\"));
        }
    }

    #[test]
    fn name_conversion_accepts_the_default_endpoint() {
        let endpoint = default_endpoint();
        assert!(to_name(&endpoint).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn parent_dir_is_the_nayuta_directory() {
        let parent = endpoint_parent_dir("/run/user/1000/nayuta/daemon.sock").unwrap();
        assert_eq!(parent, std::path::Path::new("/run/user/1000/nayuta"));
    }
}
