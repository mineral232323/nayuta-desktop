//! `nayuta-settings`: non-resident Tauri v2 settings app for Nayuta desktop IME.
//!
//! Launches on demand, talks to `nayuta-daemon` over `nayuta-client` (falling back to direct
//! `config.toml` read/write when the daemon is offline), and exits completely as soon as the
//! window closes (zero resident memory).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io;
use std::path::Path;
use std::time::Duration;

use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_proto::keymap::{Chord, Keymap};
use nayuta_proto::{default_config_path, default_endpoint, EngineStatus, NayutaConfig, Response};
use nayuta_updater::{
    apply_update as run_apply_update, check_for_updates, UpdateApplyResult, UpdateCheckResult,
    UpdaterConfig,
};
use serde::Serialize;

const CONFIG_HEADER: &str = "# Nayuta desktop IME configuration\n\
# Edited automatically by nayuta-settings / nayuta-cli, or edit by hand.\n\n";

#[derive(Debug, Serialize)]
struct StatusPayload {
    engine_status: String,
    has_scorer: bool,
    has_refiner: bool,
    online_updates: u64,
    user_dict_entries: usize,
    daemon_pid: u32,
}

#[derive(Debug, Serialize)]
struct DictEntry {
    reading: String,
    surface: String,
}

#[derive(Debug, Serialize)]
struct AppStatePayload {
    daemon_connected: bool,
    daemon_error: Option<String>,
    endpoint: String,
    config_path: String,
    current_version: String,
    status: Option<StatusPayload>,
    config: NayutaConfig,
    user_dict: Vec<DictEntry>,
    english_words: String,
}

#[derive(Debug, Serialize)]
struct SaveConfigResult {
    config: NayutaConfig,
    daemon_connected: bool,
}

fn engine_status_label(status: EngineStatus) -> &'static str {
    match status {
        EngineStatus::Loading => "loading",
        EngineStatus::Ready => "ready",
        EngineStatus::Degraded => "degraded",
        EngineStatus::Failed => "failed",
    }
}

fn connect_daemon() -> Result<NayutaClient, String> {
    let config = ClientConfig {
        client_name: "nayuta-settings".to_string(),
        auto_spawn: true,
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    };
    NayutaClient::connect_or_spawn(config).map_err(|e| e.to_string())
}

fn load_config_offline(path: &Path) -> NayutaConfig {
    let Ok(text) = std::fs::read_to_string(path) else {
        return NayutaConfig::default();
    };
    toml::from_str::<NayutaConfig>(&text)
        .map(NayutaConfig::sanitized)
        .unwrap_or_default()
}

fn save_config_offline(path: &Path, config: &NayutaConfig) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let body = toml::to_string_pretty(config)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let content = format!("{CONFIG_HEADER}{body}");
    let tmp = path.with_file_name(format!(".config.toml.tmp.{}", std::process::id()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Chords in `keymap` that a text service must not claim.
///
/// Returns the chords themselves rather than display strings so the GUI can match them against its
/// own rows structurally, without depending on how either side formats a key name. The daemon drops
/// these in `NayutaConfig::sanitized`, so the GUI asks first and warns the user instead of letting
/// a binding disappear silently after saving.
#[tauri::command]
fn keymap_conflicts(keymap: Keymap) -> Vec<Chord> {
    keymap.conflicts()
}

/// The built-in mode-switch bindings, for the 「既定に戻す」 button.
#[tauri::command]
fn default_keymap() -> Keymap {
    Keymap::default()
}

fn map_entries(entries: Vec<(String, String)>) -> Vec<DictEntry> {
    entries
        .into_iter()
        .map(|(reading, surface)| DictEntry { reading, surface })
        .collect()
}

#[tauri::command]
fn get_state() -> Result<AppStatePayload, String> {
    let config_path = default_config_path();
    let endpoint = default_endpoint();

    match connect_daemon() {
        Ok(mut client) => {
            let hello = client.hello_info();
            let status = client.status().ok().map(|s| StatusPayload {
                engine_status: engine_status_label(s.engine_status).to_string(),
                has_scorer: s.has_scorer,
                has_refiner: s.has_refiner,
                online_updates: s.online_updates,
                user_dict_entries: s.user_dict_entries,
                daemon_pid: hello.daemon_pid,
            });
            let config = client
                .get_config()
                .unwrap_or_else(|_| load_config_offline(&config_path));
            let user_dict = client
                .user_dict_list()
                .map(map_entries)
                .unwrap_or_default();
            let english_words = client.english_words_get().unwrap_or_default();

            Ok(AppStatePayload {
                daemon_connected: true,
                daemon_error: None,
                endpoint,
                config_path: config_path.display().to_string(),
                current_version: nayuta_proto::VERSION.to_string(),
                status,
                config,
                user_dict,
                english_words,
            })
        }
        Err(err) => Ok(AppStatePayload {
            daemon_connected: false,
            daemon_error: Some(err),
            endpoint,
            config_path: config_path.display().to_string(),
            current_version: nayuta_proto::VERSION.to_string(),
            status: None,
            config: load_config_offline(&config_path),
            user_dict: Vec::new(),
            english_words: String::new(),
        }),
    }
}

#[tauri::command]
fn save_config(config: NayutaConfig) -> Result<SaveConfigResult, String> {
    let sanitized = config.sanitized();
    match connect_daemon() {
        Ok(mut client) => {
            let saved = client.set_config(&sanitized).map_err(|e| e.to_string())?;
            Ok(SaveConfigResult {
                config: saved,
                daemon_connected: true,
            })
        }
        Err(_) => {
            let path = default_config_path();
            save_config_offline(&path, &sanitized)
                .map_err(|e| format!("config.toml の保存に失敗しました: {e}"))?;
            Ok(SaveConfigResult {
                config: sanitized,
                daemon_connected: false,
            })
        }
    }
}

#[tauri::command]
fn user_dict_add(reading: String, surface: String) -> Result<Vec<DictEntry>, String> {
    let reading = reading.trim();
    let surface = surface.trim();
    if reading.is_empty() || surface.is_empty() {
        return Err("読みと単語の両方を入力してください".to_string());
    }
    let mut client = connect_daemon()?;
    match client
        .user_dict_add(reading, surface)
        .map_err(|e| e.to_string())?
    {
        Response::Ok => {}
        Response::Error { message } => return Err(message),
        other => return Err(format!("予期しない応答: {other:?}")),
    }
    client
        .user_dict_list()
        .map(map_entries)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn user_dict_remove(reading: String, surface: String) -> Result<Vec<DictEntry>, String> {
    let mut client = connect_daemon()?;
    match client
        .user_dict_remove(&reading, &surface)
        .map_err(|e| e.to_string())?
    {
        Response::Ok => {}
        Response::Error { message } => return Err(message),
        other => return Err(format!("予期しない応答: {other:?}")),
    }
    client
        .user_dict_list()
        .map(map_entries)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_english_words(content: String) -> Result<(), String> {
    let mut client = connect_daemon()?;
    client
        .english_words_set(&content)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn reset_learning() -> Result<(), String> {
    let mut client = connect_daemon()?;
    client.reset_learning().map_err(|e| e.to_string())
}

#[tauri::command]
fn user_dict_export() -> Result<String, String> {
    let mut client = connect_daemon()?;
    let tsv = client.user_dict_export().map_err(|e| e.to_string())?;
    save_exported_file("nayuta-user-dict.tsv", &tsv)
}

#[tauri::command]
fn user_dict_import(tsv: String) -> Result<(usize, Vec<DictEntry>), String> {
    let mut client = connect_daemon()?;
    let added = client.user_dict_import(&tsv).map_err(|e| e.to_string())?;
    let list = client
        .user_dict_list()
        .map(map_entries)
        .map_err(|e| e.to_string())?;
    Ok((added, list))
}

#[tauri::command]
fn user_dict_clear() -> Result<Vec<DictEntry>, String> {
    let mut client = connect_daemon()?;
    client.user_dict_clear().map_err(|e| e.to_string())?;
    Ok(Vec::new())
}

#[tauri::command]
fn learning_export() -> Result<String, String> {
    let mut client = connect_daemon()?;
    let json = client.learning_export().map_err(|e| e.to_string())?;
    save_exported_file("nayuta-online.json", &json)
}

#[tauri::command]
fn learning_import(json: String) -> Result<u64, String> {
    let mut client = connect_daemon()?;
    client.learning_import(&json).map_err(|e| e.to_string())
}

fn save_exported_file(default_name: &str, content: &str) -> Result<String, String> {
    let chosen = pick_save_path(default_name);
    let path = match chosen {
        Some(Some(p)) => p,
        Some(None) => return Err("キャンセルしました".to_string()),
        None => {
            let base = dirs_download_or_home();
            std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
            base.join(default_name)
        }
    };
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

/// Returns `Some(Some(path))` when a native save dialog chose a path, `Some(None)` if the user
/// cancelled, or `None` when no native dialog helper is available.
fn pick_save_path(default_name: &str) -> Option<Option<std::path::PathBuf>> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--filename",
                default_name,
            ])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Some((!text.is_empty()).then(|| std::path::PathBuf::from(text)));
            }
            if out.status.code() == Some(1) {
                return Some(None);
            }
        }
        if let Ok(out) = std::process::Command::new("kdialog")
            .args(["--getsavefilename", default_name])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Some((!text.is_empty()).then(|| std::path::PathBuf::from(text)));
            }
            if out.status.code() == Some(1) {
                return Some(None);
            }
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        let escaped = default_name.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.SaveFileDialog; \
             $d.FileName = '{escaped}'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ Write-Output $d.FileName }} else {{ exit 2 }}"
        );
        if let Ok(out) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &script])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Some((!text.is_empty()).then(|| std::path::PathBuf::from(text)));
            }
            if out.status.code() == Some(2) {
                return Some(None);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = default_name;
        None
    }
}

fn dirs_download_or_home() -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let home = home.unwrap_or_else(|| std::path::PathBuf::from("."));
    let downloads = home.join("Downloads");
    if downloads.is_dir() {
        downloads
    } else {
        home
    }
}

#[tauri::command]
fn restart_daemon() -> Result<(), String> {
    if let Ok(mut client) = NayutaClient::connect(ClientConfig {
        client_name: "nayuta-settings".to_string(),
        auto_spawn: false,
        timeout: Duration::from_secs(1),
        ..ClientConfig::default()
    }) {
        let _ = client.shutdown();
    }
    // Brief pause so the old daemon removes its socket before auto-spawning a fresh one.
    std::thread::sleep(Duration::from_millis(120));
    connect_daemon().map(|_| ())
}

#[tauri::command]
async fn check_updates(include_prereleases: bool) -> Result<UpdateCheckResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = UpdaterConfig::from_env(include_prereleases);
        check_for_updates(&cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn apply_update(check: UpdateCheckResult) -> Result<UpdateApplyResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        run_apply_update(&check, true).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_release_page(url: String) -> Result<(), String> {
    if !url.starts_with("https://github.com/") {
        return Err("許可されていない URL です".to_string());
    }
    #[cfg(target_os = "linux")]
    let spawn = std::process::Command::new("xdg-open").arg(&url).spawn();
    #[cfg(target_os = "windows")]
    let spawn = std::process::Command::new("cmd")
        .args(["/C", "start", "", &url])
        .spawn();
    #[cfg(target_os = "macos")]
    let spawn = std::process::Command::new("open").arg(&url).spawn();
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    let spawn: std::io::Result<std::process::Child> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unsupported OS",
    ));
    spawn.map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn exit_app(app: tauri::AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn restart_app(app: tauri::AppHandle) -> Result<(), String> {
    let mut exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // After an in-place Linux tarball/.deb update overwrites the running binary, `/proc/self/exe`
    // resolves with a trailing ` (deleted)` suffix; launch the updated on-disk path instead.
    #[cfg(unix)]
    if !exe.exists() {
        let raw = exe.to_string_lossy();
        if let Some(clean) = raw.strip_suffix(" (deleted)") {
            let candidate = std::path::PathBuf::from(clean);
            if candidate.exists() {
                exe = candidate;
            }
        }
    }
    std::process::Command::new(&exe)
        .spawn()
        .map_err(|e| format!("設定アプリを再起動できませんでした: {e}"))?;
    app.exit(0);
    Ok(())
}

fn main() {
    // On Wayland sessions, GTK3's `im-fcitx5.so` module misreports the WebKitGTK preedit caret
    // offset (anchoring it before the preedit text), whereas GTK3's native `wayland` IM module
    // (`zwp_text_input_v3`) places the caret accurately at the end of the preedit.
    #[cfg(target_os = "linux")]
    {
        let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let forced_x11 = std::env::var("GDK_BACKEND")
            .map(|v| v.trim().eq_ignore_ascii_case("x11"))
            .unwrap_or(false);
        let keep_env = std::env::var_os("NAYUTA_KEEP_GTK_IM_MODULE").is_some();
        if on_wayland && !forced_x11 && !keep_env {
            std::env::set_var("GTK_IM_MODULE", "wayland");
        }
    }

    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "linux")]
            {
                use tauri::Manager;
                use webkit2gtk::{InputMethodContextExt, WebViewExt};
                // `wry` calls `input_context.set_enable_preedit(false)` on WebKitGTK, which hides
                // inline IME preedit inside `<input>` / `<textarea>` until commit. Re-enable it
                // so Japanese composition renders inline naturally.
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.with_webview(|platform| {
                        if let Some(im_ctx) = platform.inner().input_method_context() {
                            im_ctx.set_enable_preedit(true);
                        }
                    });
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = app;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_config,
            user_dict_add,
            user_dict_remove,
            user_dict_export,
            user_dict_import,
            user_dict_clear,
            save_english_words,
            reset_learning,
            learning_export,
            learning_import,
            restart_daemon,
            check_updates,
            apply_update,
            open_release_page,
            exit_app,
            restart_app,
            keymap_conflicts,
            default_keymap,
        ])
        .run(tauri::generate_context!())
        .expect("error while running nayuta-settings");
}
