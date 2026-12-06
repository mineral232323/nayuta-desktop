//! Installation layout detection, network fetch via `curl`, and update application.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{
    ApplyStatus, InstallKind, ReleaseAsset, ReleaseInfo, Result, UpdateApplyResult,
    UpdateCheckResult, UpdateError, UpdaterConfig, LINUX_CHECKSUM_ASSET, LINUX_TARBALL_ASSET,
    WINDOWS_CHECKSUM_ASSET, WINDOWS_INSTALLER_ASSET, WINDOWS_ZIP_ASSET,
};
use crate::parse::{
    is_newer_version, parse_github_releases_json, parse_releases_atom_feed, parse_sha256sums,
    validate_download_url, verify_sha256_file,
};

/// Detects how Nayuta is installed based on the current executable path and platform checks.
pub fn detect_install_kind() -> InstallKind {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => {
            return InstallKind::Unsupported {
                os: std::env::consts::OS.to_string(),
            }
        }
    };
    detect_install_kind_for_exe(&exe)
}

fn detect_install_kind_for_exe(exe: &Path) -> InstallKind {
    #[cfg(target_os = "linux")]
    {
        let has_dpkg = is_deb_installed();
        let prefix = exe
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/usr/local"));
        let has_manifest = prefix.join("share/nayuta/install-manifest.txt").is_file();
        let writable = is_dir_writable(&prefix) && is_dir_writable(&prefix.join("bin"));
        detect_install_kind_parts("linux", exe, has_dpkg, has_manifest, writable, false)
    }
    #[cfg(target_os = "windows")]
    {
        let install_dir = exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let has_uninstaller = install_dir.join("unins000.exe").is_file();
        detect_install_kind_parts("windows", exe, false, false, false, has_uninstaller)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = exe;
        InstallKind::Unsupported {
            os: std::env::consts::OS.to_string(),
        }
    }
}

/// Pure installation-kind classifier for unit testing across platforms.
pub fn detect_install_kind_parts(
    os: &str,
    exe: &Path,
    has_dpkg_nayuta: bool,
    has_user_manifest: bool,
    prefix_writable: bool,
    has_windows_uninstaller: bool,
) -> InstallKind {
    if is_cargo_target_exe(exe) {
        return InstallKind::Development;
    }
    match os {
        "linux" => {
            let prefix = exe
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("/usr/local"));
            if has_dpkg_nayuta && prefix == Path::new("/usr") {
                return InstallKind::LinuxDeb;
            }
            if prefix_writable && (has_user_manifest || !prefix.starts_with("/usr")) {
                InstallKind::LinuxUserTarball { prefix }
            } else {
                InstallKind::LinuxSystemTarball { prefix }
            }
        }
        "windows" => {
            let install_dir = exe
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            if has_windows_uninstaller {
                InstallKind::WindowsInnoSetup { install_dir }
            } else {
                InstallKind::WindowsPortable { install_dir }
            }
        }
        other => InstallKind::Unsupported {
            os: other.to_string(),
        },
    }
}

fn is_cargo_target_exe(exe: &Path) -> bool {
    let mut prev_target = false;
    for comp in exe.components() {
        let part = comp.as_os_str().to_string_lossy();
        if prev_target && (part == "debug" || part == "release") {
            return true;
        }
        prev_target = part == "target";
    }
    false
}

#[cfg(target_os = "linux")]
fn is_deb_installed() -> bool {
    Command::new("dpkg")
        .args(["-s", "nayuta"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".nayuta-write-probe.{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Picks the downloadable artifact and SHA-256 manifest matching `kind`.
pub fn select_assets_for_install(
    release: &ReleaseInfo,
    kind: &InstallKind,
) -> (Option<ReleaseAsset>, Option<ReleaseAsset>) {
    let find = |name: &str| release.assets.iter().find(|a| a.name == name).cloned();
    match kind {
        InstallKind::LinuxDeb => {
            let deb = release
                .assets
                .iter()
                .find(|a| a.name.ends_with("_amd64.deb") || a.name.ends_with(".deb"))
                .cloned();
            (deb, find(LINUX_CHECKSUM_ASSET))
        }
        InstallKind::LinuxUserTarball { .. } | InstallKind::LinuxSystemTarball { .. } => {
            (find(LINUX_TARBALL_ASSET), find(LINUX_CHECKSUM_ASSET))
        }
        InstallKind::WindowsInnoSetup { .. } => {
            (find(WINDOWS_INSTALLER_ASSET), find(WINDOWS_CHECKSUM_ASSET))
        }
        InstallKind::WindowsPortable { .. } => {
            (find(WINDOWS_ZIP_ASSET), find(WINDOWS_CHECKSUM_ASSET))
        }
        InstallKind::Development => {
            if cfg!(target_os = "windows") {
                (find(WINDOWS_INSTALLER_ASSET), find(WINDOWS_CHECKSUM_ASSET))
            } else {
                (find(LINUX_TARBALL_ASSET), find(LINUX_CHECKSUM_ASSET))
            }
        }
        InstallKind::Unsupported { .. } => (None, None),
    }
}

/// Queries GitHub Releases (falling back to `releases.atom`) and compares versions.
pub fn check_for_updates(config: &UpdaterConfig) -> Result<UpdateCheckResult> {
    let install_kind = detect_install_kind();
    let allowed_insecure = insecure_override_base(config);
    let latest = fetch_latest_release(config, allowed_insecure.as_deref())?;
    let update_available = latest
        .as_ref()
        .is_some_and(|rel| is_newer_version(&config.current_version, &rel.tag_name));
    let (recommended_asset, checksum_asset) = latest
        .as_ref()
        .map(|rel| select_assets_for_install(rel, &install_kind))
        .unwrap_or((None, None));

    Ok(UpdateCheckResult {
        current_version: config.current_version.clone(),
        latest,
        update_available,
        install_kind,
        recommended_asset,
        checksum_asset,
        allowed_insecure_base: allowed_insecure,
    })
}

fn insecure_override_base(config: &UpdaterConfig) -> Option<String> {
    if !config.api_base.starts_with("https://") {
        return Some(config.api_base.clone());
    }
    if !config.github_base.starts_with("https://") {
        return Some(config.github_base.clone());
    }
    None
}

fn fetch_latest_release(
    config: &UpdaterConfig,
    allowed_insecure: Option<&str>,
) -> Result<Option<ReleaseInfo>> {
    let api_url = format!("{}/repos/{}/releases?per_page=10", config.api_base, config.repo);
    match fetch_text(&api_url, allowed_insecure, true) {
        Ok(json) => parse_github_releases_json(&json, config.include_prereleases),
        Err(api_err) => {
            tracing::warn!("GitHub API release check failed ({api_err}); falling back to Atom feed");
            let atom_url = format!("{}/{}/releases.atom", config.github_base, config.repo);
            let xml = fetch_text(&atom_url, allowed_insecure, false).map_err(|atom_err| {
                UpdateError::Network {
                    url: atom_url,
                    message: format!("{atom_err} (after API failure: {api_err})"),
                }
            })?;
            parse_releases_atom_feed(
                &xml,
                &config.repo,
                &config.github_base,
                config.include_prereleases,
            )
        }
    }
}

/// Downloads, verifies SHA-256 (when provided by the release), and applies the update.
pub fn apply_update(
    check: &UpdateCheckResult,
    allow_gui_elevation: bool,
) -> Result<UpdateApplyResult> {
    if !check.update_available {
        return Ok(UpdateApplyResult {
            status: ApplyStatus::UpToDate,
            version: check.current_version.clone(),
            message: format!("現在のバージョン ({}) は最新です。", check.current_version),
            command_hint: None,
            downloaded_path: None,
        });
    }
    let Some(latest) = &check.latest else {
        return Err(UpdateError::AssetMissing);
    };
    let Some(asset) = &check.recommended_asset else {
        return Err(UpdateError::AssetMissing);
    };

    let staging = create_staging_dir()?;
    let asset_path = staging.join(&asset.name);
    download_file(
        &asset.download_url,
        &asset_path,
        check.allowed_insecure_base.as_deref(),
    )?;
    set_world_readable(&asset_path);

    if let Some(checksum_asset) = &check.checksum_asset {
        let checksum_text = fetch_text(
            &checksum_asset.download_url,
            check.allowed_insecure_base.as_deref(),
            false,
        )?;
        let expected = parse_sha256sums(&checksum_text, &asset.name).ok_or_else(|| {
            UpdateError::ChecksumMissing {
                file: asset.name.clone(),
                manifest: checksum_asset.name.clone(),
            }
        })?;
        verify_sha256_file(&asset_path, &expected)?;
    }

    apply_staged_asset(
        &check.install_kind,
        latest,
        &staging,
        &asset_path,
        allow_gui_elevation,
    )
}

fn apply_staged_asset(
    kind: &InstallKind,
    latest: &ReleaseInfo,
    staging: &Path,
    asset_path: &Path,
    allow_gui_elevation: bool,
) -> Result<UpdateApplyResult> {
    match kind {
        InstallKind::LinuxUserTarball { prefix } => {
            let result = run_linux_tarball_install(staging, asset_path, prefix, false);
            let _ = std::fs::remove_dir_all(staging);
            result?;
            reload_linux_ime_processes();
            Ok(UpdateApplyResult {
                status: ApplyStatus::UpdatedRestartRequired,
                version: latest.tag_name.clone(),
                message: format!(
                    "{} へ更新しました。設定アプリを再起動すると新しい画面が反映されます。",
                    latest.tag_name
                ),
                command_hint: None,
                downloaded_path: None,
            })
        }
        InstallKind::LinuxSystemTarball { prefix } => {
            if allow_gui_elevation
                && has_command("pkexec")
                && run_linux_tarball_install(staging, asset_path, prefix, true).is_ok()
            {
                let _ = std::fs::remove_dir_all(staging);
                reload_linux_ime_processes();
                return Ok(UpdateApplyResult {
                    status: ApplyStatus::UpdatedRestartRequired,
                    version: latest.tag_name.clone(),
                    message: format!(
                        "{} へ更新しました。設定アプリを再起動すると新しい画面が反映されます。",
                        latest.tag_name
                    ),
                    command_hint: None,
                    downloaded_path: None,
                });
            }
            let _ = std::fs::remove_dir_all(staging);
            let cmd = format!(
                "curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta-desktop/main/packaging/linux/install.sh | bash -s -- --system --force --version {}",
                latest.tag_name
            );
            Ok(UpdateApplyResult {
                status: ApplyStatus::ManualCommandRequired,
                version: latest.tag_name.clone(),
                message: "システム領域へのインストールには管理者権限が必要です。端末で次のコマンドを実行してください。".to_string(),
                command_hint: Some(cmd),
                downloaded_path: None,
            })
        }
        InstallKind::LinuxDeb => {
            if allow_gui_elevation && has_command("pkexec") {
                let status = Command::new("pkexec")
                    .args(["apt-get", "install", "-y"])
                    .arg(asset_path)
                    .status();
                if status.is_ok_and(|s| s.success()) {
                    let _ = std::fs::remove_dir_all(staging);
                    reload_linux_ime_processes();
                    return Ok(UpdateApplyResult {
                        status: ApplyStatus::UpdatedRestartRequired,
                        version: latest.tag_name.clone(),
                        message: format!(
                            "{} (.deb) へ更新しました。設定アプリを再起動してください。",
                            latest.tag_name
                        ),
                        command_hint: None,
                        downloaded_path: None,
                    });
                }
            }
            let cmd = format!("sudo apt install \"{}\"", asset_path.display());
            Ok(UpdateApplyResult {
                status: ApplyStatus::ManualCommandRequired,
                version: latest.tag_name.clone(),
                message: format!(
                    "{} の .deb パッケージをダウンロードしました。端末で次を実行して更新してください。",
                    latest.tag_name
                ),
                command_hint: Some(cmd),
                downloaded_path: Some(asset_path.to_path_buf()),
            })
        }
        InstallKind::WindowsInnoSetup { .. } => {
            Command::new(asset_path)
                .args(["/SILENT", "/NORESTART"])
                .spawn()
                .map_err(|e| {
                    UpdateError::Apply(format!(
                        "インストーラ {} を起動できませんでした: {e}",
                        asset_path.display()
                    ))
                })?;
            Ok(UpdateApplyResult {
                status: ApplyStatus::InstallerLaunched,
                version: latest.tag_name.clone(),
                message: format!(
                    "{} のインストーラを起動しました。インストール完了までお待ちください。",
                    latest.tag_name
                ),
                command_hint: None,
                downloaded_path: Some(asset_path.to_path_buf()),
            })
        }
        InstallKind::WindowsPortable { .. } | InstallKind::Development => {
            Ok(UpdateApplyResult {
                status: ApplyStatus::ManualCommandRequired,
                version: latest.tag_name.clone(),
                message: format!(
                    "パッケージを {} にダウンロードしました。手動で差し替えてください。",
                    asset_path.display()
                ),
                command_hint: Some(latest.html_url.clone()),
                downloaded_path: Some(asset_path.to_path_buf()),
            })
        }
        InstallKind::Unsupported { os } => Err(UpdateError::Apply(format!(
            "unsupported platform: {os}"
        ))),
    }
}

fn run_linux_tarball_install(
    staging: &Path,
    archive: &Path,
    prefix: &Path,
    elevated: bool,
) -> Result<()> {
    let extract_dir = staging.join("extracted");
    std::fs::create_dir_all(&extract_dir)?;

    let tar_out = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(&extract_dir)
        .output()?;
    if !tar_out.status.success() {
        return Err(UpdateError::Apply(format!(
            "tar extract failed: {}",
            String::from_utf8_lossy(&tar_out.stderr).trim()
        )));
    }

    let script = extract_dir.join("nayuta-linux-x64/install.sh");
    if !script.is_file() {
        return Err(UpdateError::Apply(format!(
            "missing installer inside tarball: {}",
            script.display()
        )));
    }

    let out = if elevated {
        Command::new("pkexec")
            .arg("bash")
            .arg(&script)
            .arg("--force")
            .arg("--prefix")
            .arg(prefix)
            .output()?
    } else {
        Command::new("bash")
            .arg(&script)
            .arg("--force")
            .arg("--prefix")
            .arg(prefix)
            .output()?
    };

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(UpdateError::Apply(format!(
            "install.sh failed ({}): {}",
            out.status,
            if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            }
        )));
    }
    Ok(())
}

fn reload_linux_ime_processes() {
    #[cfg(target_os = "linux")]
    {
        if let Ok(mut client) = nayuta_client::NayutaClient::connect(nayuta_client::ClientConfig {
            client_name: "nayuta-updater".to_string(),
            auto_spawn: false,
            timeout: std::time::Duration::from_secs(1),
            ..nayuta_client::ClientConfig::default()
        }) {
            let _ = client.shutdown();
        }
        if is_process_running("fcitx5") {
            // `fcitx5-remote -r` only reloads config and keeps the old `nayuta.so` mapped in RAM;
            // replace the daemonized fcitx5 process (`-dr`) so it dlopens the updated addon.
            if has_command("fcitx5") {
                let _ = Command::new("fcitx5")
                    .arg("-dr")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            } else if has_command("fcitx5-remote") {
                let _ = Command::new("fcitx5-remote").arg("-r").status();
            }
        }
        if is_process_running("ibus-daemon") && has_command("ibus-daemon") {
            let _ = Command::new("ibus-daemon").arg("-drx").status();
        }
    }
}

#[cfg(target_os = "linux")]
fn is_process_running(name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", name])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn has_command(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    let probe = Command::new("where").arg(name).output();
    #[cfg(not(target_os = "windows"))]
    let probe = Command::new("which").arg(name).output();
    probe.is_ok_and(|o| o.status.success())
}

fn create_staging_dir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("nayuta-update-{}", std::process::id()));
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
    }
    Ok(dir)
}

fn set_world_readable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn curl_binary() -> &'static str {
    if cfg!(target_os = "windows") {
        "curl.exe"
    } else {
        "curl"
    }
}

fn fetch_text(
    url: &str,
    allowed_insecure: Option<&str>,
    github_api_headers: bool,
) -> Result<String> {
    validate_download_url(url, allowed_insecure)?;
    let mut cmd = Command::new(curl_binary());
    cmd.args([
        "-fsSL",
        "--retry",
        "2",
        "--connect-timeout",
        "8",
        "--max-time",
        "25",
        "-A",
        "nayuta-updater",
    ]);
    if allowed_insecure.is_none() {
        cmd.args(["--proto", "=https"]);
    }
    if github_api_headers {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    cmd.arg(url);

    let out = cmd.output().map_err(|e| UpdateError::Network {
        url: url.to_string(),
        message: e.to_string(),
    })?;
    if !out.status.success() {
        return Err(UpdateError::Network {
            url: url.to_string(),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    String::from_utf8(out.stdout).map_err(|e| UpdateError::Parse(e.to_string()))
}

fn download_file(url: &str, dest: &Path, allowed_insecure: Option<&str>) -> Result<()> {
    validate_download_url(url, allowed_insecure)?;
    let mut cmd = Command::new(curl_binary());
    cmd.args([
        "-fL",
        "--retry",
        "2",
        "--connect-timeout",
        "10",
        "--max-time",
        "300",
        "-A",
        "nayuta-updater",
    ]);
    if allowed_insecure.is_none() {
        cmd.args(["--proto", "=https"]);
    }
    cmd.arg("-o").arg(dest).arg(url);

    let out = cmd.output().map_err(|e| UpdateError::Network {
        url: url.to_string(),
        message: e.to_string(),
    })?;
    if !out.status.success() {
        return Err(UpdateError::Network {
            url: url.to_string(),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_install_kinds_accurately() {
        assert_eq!(
            detect_install_kind_parts(
                "linux",
                Path::new("/home/user/repo/target/release/nayuta-cli"),
                false,
                false,
                true,
                false,
            ),
            InstallKind::Development
        );
        assert_eq!(
            detect_install_kind_parts(
                "linux",
                Path::new("/home/user/.local/bin/nayuta-settings"),
                false,
                true,
                true,
                false,
            ),
            InstallKind::LinuxUserTarball {
                prefix: PathBuf::from("/home/user/.local")
            }
        );
        assert_eq!(
            detect_install_kind_parts(
                "linux",
                Path::new("/usr/bin/nayuta-cli"),
                true,
                false,
                false,
                false,
            ),
            InstallKind::LinuxDeb
        );
        assert_eq!(
            detect_install_kind_parts(
                "linux",
                Path::new("/usr/local/bin/nayuta-cli"),
                false,
                false,
                false,
                false,
            ),
            InstallKind::LinuxSystemTarball {
                prefix: PathBuf::from("/usr/local")
            }
        );
        assert_eq!(
            detect_install_kind_parts(
                "windows",
                Path::new("C:/Program Files/Nayuta/nayuta-settings.exe"),
                false,
                false,
                false,
                true,
            ),
            InstallKind::WindowsInnoSetup {
                install_dir: PathBuf::from("C:/Program Files/Nayuta")
            }
        );
        assert_eq!(
            detect_install_kind_parts(
                "windows",
                Path::new("D:/Tools/nayuta/nayuta-cli.exe"),
                false,
                false,
                false,
                false,
            ),
            InstallKind::WindowsPortable {
                install_dir: PathBuf::from("D:/Tools/nayuta")
            }
        );
    }

    #[test]
    fn selects_expected_assets_per_install_kind() {
        let release = ReleaseInfo {
            tag_name: "v0.1.7-pre".to_string(),
            version: "0.1.7-pre".to_string(),
            title: "v0.1.7-pre".to_string(),
            body: String::new(),
            html_url: "https://github.com/o/r/releases/tag/v0.1.7-pre".to_string(),
            prerelease: true,
            published_at: String::new(),
            assets: vec![
                ReleaseAsset {
                    name: "nayuta-linux-x64.tar.gz".to_string(),
                    download_url: "https://example.com/tar".to_string(),
                    size: 1,
                },
                ReleaseAsset {
                    name: "nayuta_0.1.7-pre_amd64.deb".to_string(),
                    download_url: "https://example.com/deb".to_string(),
                    size: 2,
                },
                ReleaseAsset {
                    name: "SHA256SUMS-linux.txt".to_string(),
                    download_url: "https://example.com/sums-linux".to_string(),
                    size: 3,
                },
                ReleaseAsset {
                    name: "NayutaSetup-x64.exe".to_string(),
                    download_url: "https://example.com/exe".to_string(),
                    size: 4,
                },
                ReleaseAsset {
                    name: "nayuta-windows-x64.zip".to_string(),
                    download_url: "https://example.com/zip".to_string(),
                    size: 5,
                },
                ReleaseAsset {
                    name: "SHA256SUMS-windows.txt".to_string(),
                    download_url: "https://example.com/sums-win".to_string(),
                    size: 6,
                },
            ],
        };

        let (tar, sum) = select_assets_for_install(
            &release,
            &InstallKind::LinuxUserTarball {
                prefix: PathBuf::from("/home/u/.local"),
            },
        );
        assert_eq!(tar.unwrap().name, "nayuta-linux-x64.tar.gz");
        assert_eq!(sum.unwrap().name, "SHA256SUMS-linux.txt");

        let (deb, _) = select_assets_for_install(&release, &InstallKind::LinuxDeb);
        assert_eq!(deb.unwrap().name, "nayuta_0.1.7-pre_amd64.deb");

        let (exe, sum) = select_assets_for_install(
            &release,
            &InstallKind::WindowsInnoSetup {
                install_dir: PathBuf::from(r"C:\Program Files\Nayuta"),
            },
        );
        assert_eq!(exe.unwrap().name, "NayutaSetup-x64.exe");
        assert_eq!(sum.unwrap().name, "SHA256SUMS-windows.txt");

        let (zip, _) = select_assets_for_install(
            &release,
            &InstallKind::WindowsPortable {
                install_dir: PathBuf::from(r"D:\nayuta"),
            },
        );
        assert_eq!(zip.unwrap().name, "nayuta-windows-x64.zip");
    }

    #[test]
    fn enforces_https_unless_explicitly_overridden() {
        assert!(validate_download_url("https://github.com/a/b", None).is_ok());
        assert!(validate_download_url("http://github.com/a/b", None).is_err());
        assert!(validate_download_url("http://127.0.0.1:8080/a", Some("http://127.0.0.1:8080")).is_ok());
    }
}
