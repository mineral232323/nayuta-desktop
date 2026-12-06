//! Data types and configuration for release checking and update application.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Default GitHub repository hosting desktop releases.
pub const DEFAULT_REPO: &str = "mineral232323/nayuta-desktop";
/// Default GitHub REST API base URL.
pub const DEFAULT_API_BASE: &str = "https://api.github.com";
/// Default GitHub web base URL (Atom feed + release downloads).
pub const DEFAULT_GITHUB_BASE: &str = "https://github.com";

/// Environment variable overriding the GitHub `owner/repo`.
pub const REPO_ENV: &str = "NAYUTA_REPO";
/// Environment variable overriding the GitHub API base URL (for local tests).
pub const UPDATE_API_BASE_ENV: &str = "NAYUTA_UPDATE_API_BASE";
/// Environment variable overriding the GitHub web base URL (for local tests).
pub const UPDATE_GITHUB_BASE_ENV: &str = "NAYUTA_RELEASE_BASE";

/// Linux self-contained tarball asset name.
pub const LINUX_TARBALL_ASSET: &str = "nayuta-linux-x64.tar.gz";
/// Linux checksum manifest uploaded alongside release artifacts.
pub const LINUX_CHECKSUM_ASSET: &str = "SHA256SUMS-linux.txt";
/// Windows Inno Setup installer asset name.
pub const WINDOWS_INSTALLER_ASSET: &str = "NayutaSetup-x64.exe";
/// Windows portable zip asset name.
pub const WINDOWS_ZIP_ASSET: &str = "nayuta-windows-x64.zip";
/// Windows checksum manifest uploaded alongside release artifacts.
pub const WINDOWS_CHECKSUM_ASSET: &str = "SHA256SUMS-windows.txt";

/// Configuration for [`check_for_updates`](crate::check_for_updates).
#[derive(Debug, Clone)]
pub struct UpdaterConfig {
    /// GitHub `owner/repo` slug.
    pub repo: String,
    /// Whether pre-releases (e.g. `v0.1.6-pre`) qualify as update targets.
    pub include_prereleases: bool,
    /// Currently installed version string.
    pub current_version: String,
    /// GitHub REST API base URL.
    pub api_base: String,
    /// GitHub web base URL (used for Atom fallback and synthesized URLs).
    pub github_base: String,
}

impl Default for UpdaterConfig {
    fn default() -> Self {
        Self::from_env(true)
    }
}

impl UpdaterConfig {
    /// Builds a config honoring `NAYUTA_REPO`, `NAYUTA_UPDATE_API_BASE`, and `NAYUTA_RELEASE_BASE`.
    pub fn from_env(include_prereleases: bool) -> Self {
        let repo = non_empty_env(REPO_ENV).unwrap_or_else(|| DEFAULT_REPO.to_string());
        let api_base = non_empty_env(UPDATE_API_BASE_ENV)
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let github_base = non_empty_env(UPDATE_GITHUB_BASE_ENV)
            .unwrap_or_else(|| DEFAULT_GITHUB_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        UpdaterConfig {
            repo,
            include_prereleases,
            current_version: nayuta_proto::VERSION.to_string(),
            api_base,
            github_base,
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// One downloadable file attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

/// Metadata for one GitHub release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub title: String,
    pub body: String,
    pub html_url: String,
    pub prerelease: bool,
    pub published_at: String,
    pub assets: Vec<ReleaseAsset>,
}

/// Detected installation layout of the current Nayuta binaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallKind {
    /// Linux user-writable bundle installed via `install.sh` (e.g. `~/.local`).
    LinuxUserTarball { prefix: PathBuf },
    /// Linux system package installed via `.deb` / `apt`.
    LinuxDeb,
    /// Linux tarball installed into a root-owned prefix (e.g. `/usr/local`).
    LinuxSystemTarball { prefix: PathBuf },
    /// Windows installation managed by the Inno Setup installer.
    WindowsInnoSetup { install_dir: PathBuf },
    /// Windows portable zip extraction.
    WindowsPortable { install_dir: PathBuf },
    /// Running out of a Cargo build tree (`target/debug` or `target/release`).
    Development,
    /// Current OS does not have an automated updater path yet.
    Unsupported { os: String },
}

/// Outcome of checking for a newer release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest: Option<ReleaseInfo>,
    pub update_available: bool,
    pub install_kind: InstallKind,
    pub recommended_asset: Option<ReleaseAsset>,
    pub checksum_asset: Option<ReleaseAsset>,
    /// URL base allowed for HTTP overrides in local tests (`None` requires `https://`).
    #[serde(skip)]
    pub(crate) allowed_insecure_base: Option<String>,
}

/// Result status after running [`apply_update`](crate::apply_update).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyStatus {
    /// Installed version is already up to date.
    UpToDate,
    /// Files were replaced in place; the user should restart the settings UI (daemon/IM reloaded).
    UpdatedRestartRequired,
    /// Native installer (e.g. `NayutaSetup-x64.exe`) was launched and will replace files.
    InstallerLaunched,
    /// Package requires elevated privileges or manual installation; command hint is provided.
    ManualCommandRequired,
}

/// Outcome of applying an update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateApplyResult {
    pub status: ApplyStatus,
    pub version: String,
    pub message: String,
    pub command_hint: Option<String>,
    pub downloaded_path: Option<PathBuf>,
}

/// Updater errors.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("network request failed for {url}: {message}")]
    Network { url: String, message: String },
    #[error("failed to parse release metadata: {0}")]
    Parse(String),
    #[error("unsafe download URL `{0}` (only HTTPS is permitted)")]
    UnsafeUrl(String),
    #[error("SHA-256 verification failed for {file}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    #[error("SHA-256 checksum entry for `{file}` was missing from {manifest}")]
    ChecksumMissing { file: String, manifest: String },
    #[error("no downloadable release asset for this platform")]
    AssetMissing,
    #[error("failed to apply update: {0}")]
    Apply(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Crate result alias.
pub type Result<T> = std::result::Result<T, UpdateError>;
