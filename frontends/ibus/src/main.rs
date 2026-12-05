//! `ibus-engine-nayuta`: the Nayuta IBus engine binary.

use std::process::ExitCode;

use clap::Parser;
use nayuta_ibus::engine::{run, RunConfig};

/// Nayuta Japanese IME for IBus.
#[derive(Debug, Parser)]
#[command(name = "ibus-engine-nayuta", version, about, long_about = None)]
struct Args {
    /// Run as an IBus component (the mode the component descriptor execs).
    #[arg(long)]
    ibus: bool,

    /// Print the IBus component XML and exit.
    #[arg(long)]
    xml: bool,

    /// Override the nayuta-daemon socket path (default: NAYUTA_SOCKET_PATH).
    #[arg(long, value_name = "PATH")]
    socket: Option<String>,
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn main() -> ExitCode {
    let args = Args::parse();
    if args.xml {
        print!("{}", nayuta_ibus::component::XML);
        return ExitCode::SUCCESS;
    }
    init_logging();
    // `--ibus` is what the component descriptor passes; an engine started without it behaves the
    // same way, so the flag is informational.
    tracing::debug!(ibus = args.ibus, "starting the Nayuta IBus engine");

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot start the tokio runtime");
            return ExitCode::FAILURE;
        }
    };
    let config = RunConfig { socket: args.socket };
    match runtime.block_on(run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "engine stopped");
            eprintln!("ibus-engine-nayuta: {error}");
            ExitCode::FAILURE
        }
    }
}
