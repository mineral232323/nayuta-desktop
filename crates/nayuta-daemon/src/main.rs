//! `nayuta-daemon`: the resident conversion daemon.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use nayuta_daemon::{install_signal_handlers, DaemonConfig, DaemonError, DaemonServer};
use nayuta_proto::default_endpoint;
use nayuta_session::AutoEnglishMode;

#[derive(Debug, Parser)]
#[command(
    name = "nayuta-daemon",
    version,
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
    let defaults = DaemonConfig::default();
    let auto_english = match cli.auto_english.as_deref() {
        Some(raw) => match AutoEnglishMode::parse(raw) {
            Some(mode) => mode,
            None => {
                eprintln!(
                    "nayuta-daemon: invalid --auto-english value `{raw}` (expected auto|candidates|off)"
                );
                return ExitCode::FAILURE;
            }
        },
        None => defaults.auto_english,
    };
    let config = DaemonConfig {
        socket: cli.socket.unwrap_or_else(default_endpoint),
        assets: cli.assets,
        data: cli.data,
        live_ms: cli.live_ms.unwrap_or(defaults.live_ms),
        intra_threads: cli.intra_threads,
        auto_english,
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
