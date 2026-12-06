//! `nayuta-daemon`: the resident conversion daemon.

// Hide the console window on Windows release builds when launched at login or by the installer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use nayuta_daemon::{
    install_signal_handlers, load_config_file, DaemonConfig, DaemonError, DaemonServer,
};
use nayuta_proto::{default_config_path, default_endpoint, AutoEnglishConfig};
use nayuta_session::{AUTO_ENGLISH_ENV, LIVE_DELAY_ENV};

#[derive(Debug, Parser)]
#[command(
    name = "nayuta-daemon",
    version = nayuta_proto::VERSION,
    about = "Nayuta kana-kanji conversion daemon",
    long_about = "Resident conversion engine serving nayuta-client over a Unix domain socket \
                  (Linux/macOS) or a named pipe (Windows). Keys, candidates and live conversion \
                  all happen here; frontends only render UiUpdate."
)]
struct Cli {
    /// Socket path (Unix) or pipe name (Windows). Defaults to `$NAYUTA_SOCKET_PATH` or the
    /// per-user desktop path.
    #[arg(long, value_name = "PATH")]
    socket: Option<String>,
    /// Path to `config.toml` (defaults to `$NAYUTA_CONFIG_PATH` or `~/.config/nayuta/config.toml`).
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Assets directory containing `dict/` and `model/`.
    #[arg(long, value_name = "DIR")]
    assets: Option<PathBuf>,
    /// Data directory for `user_dict.tsv` and `online_learner.json`.
    #[arg(long, value_name = "DIR")]
    data: Option<PathBuf>,
    /// Live-conversion delay in milliseconds (0 disables it).
    #[arg(long, value_name = "MS")]
    live_ms: Option<u32>,
    /// ONNX Runtime intra-op thread count per model session.
    #[arg(long, value_name = "N")]
    intra_threads: Option<usize>,
    /// Lowercase auto-English mode (`auto`, `candidates`, or `off`).
    #[arg(long, value_name = "MODE")]
    auto_english: Option<String>,
}

fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(default_config_path);
    let mut user_config = load_config_file(&config_path);

    // Environment overrides (over config.toml, under CLI flags).
    if let Ok(raw) = std::env::var(LIVE_DELAY_ENV) {
        if let Ok(ms) = raw.trim().parse::<u32>() {
            user_config.live_conversion = ms > 0;
            if ms > 0 {
                user_config.live_conversion_ms = ms;
            }
        }
    }
    if let Ok(raw) = std::env::var(AUTO_ENGLISH_ENV) {
        if let Some(mode) = AutoEnglishConfig::parse(&raw) {
            user_config.auto_english = mode;
        }
    }
    if let Ok(raw) = std::env::var("NAYUTA_INTRA_THREADS") {
        if let Ok(n) = raw.trim().parse::<usize>() {
            if n > 0 {
                user_config.intra_threads = n;
            }
        }
    }

    // Explicit CLI flag overrides.
    if let Some(ms) = cli.live_ms {
        user_config.live_conversion = ms > 0;
        if ms > 0 {
            user_config.live_conversion_ms = ms;
        }
    }
    if let Some(raw) = cli.auto_english.as_deref() {
        match AutoEnglishConfig::parse(raw) {
            Some(mode) => user_config.auto_english = mode,
            None => {
                eprintln!(
                    "nayuta-daemon: invalid --auto-english value `{raw}` (expected auto|candidates|off)"
                );
                return ExitCode::FAILURE;
            }
        }
    }
    if let Some(threads) = cli.intra_threads {
        if threads > 0 {
            user_config.intra_threads = threads;
        }
    }
    let user_config = user_config.sanitized();

    let config = DaemonConfig {
        socket: cli.socket.unwrap_or_else(default_endpoint),
        assets: cli.assets,
        data: cli.data,
        live_ms: user_config.effective_live_delay_ms(),
        intra_threads: Some(user_config.intra_threads),
        auto_english: user_config.auto_english.into(),
        config_path,
        user_config: Some(user_config),
    };

    let server = match DaemonServer::bind(config) {
        Ok(server) => server,
        Err(DaemonError::AlreadyRunning(socket)) => {
            // Another daemon already serves this endpoint: nothing to do.
            eprintln!("nayuta-daemon: already running on {socket}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("nayuta-daemon: {error}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(error) = install_signal_handlers() {
        eprintln!("nayuta-daemon: cannot install signal handlers: {error}");
        return ExitCode::FAILURE;
    }
    if let Err(error) = server.serve() {
        eprintln!("nayuta-daemon: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn init_tracing() {
    let filter = std::env::var("NAYUTA_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".to_string());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .try_init();
}
