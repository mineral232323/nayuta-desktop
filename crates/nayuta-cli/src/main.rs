//! `nayuta-cli`: conversion, segmentation, REPL and parity harness for `nayuta-engine`.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use clap::{Parser, Subcommand};
use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_engine::{open_engine, Converter, NayutaEngine, Segment};
use nayuta_proto::{EngineStatus, Response};
use serde::{Deserialize, Serialize};

#[derive(Debug, Parser)]
#[command(
    name = "nayuta-cli",
    version,
    about = "Nayuta kana-kanji conversion engine CLI",
    long_about = "Converts hiragana readings with the Nayuta engine (mmap dictionary + bigram beam \
                  search + ONNX reranking + online learning)."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Convert a reading and print the ranked candidate sentences.
    Convert {
        /// Hiragana reading, e.g. `きょうはいいてんき`.
        #[arg(long)]
        text: String,
        /// Already-confirmed text preceding the reading.
        #[arg(long, default_value = "")]
        context: String,
        /// Assets directory (`dict/`, `model/`).
        #[arg(long)]
        assets: Option<PathBuf>,
        /// Data directory (`user_dict.tsv`, `online_learner.json`).
        #[arg(long)]
        data: Option<PathBuf>,
        /// Emit JSON instead of human-readable text.
        #[arg(long)]
        json: bool,
    },
    /// Split a reading into words and show each word's candidates.
    Segments {
        /// Hiragana reading.
        #[arg(long)]
        text: String,
        /// Already-confirmed text preceding the reading.
        #[arg(long, default_value = "")]
        context: String,
        /// Assets directory.
        #[arg(long)]
        assets: Option<PathBuf>,
        /// Data directory.
        #[arg(long)]
        data: Option<PathBuf>,
        /// Emit JSON instead of human-readable text.
        #[arg(long)]
        json: bool,
    },
    /// Interactive loop; loads the engine once.
    Repl {
        /// Assets directory.
        #[arg(long)]
        assets: Option<PathBuf>,
        /// Data directory.
        #[arg(long)]
        data: Option<PathBuf>,
        /// Already-confirmed text used for every line.
        #[arg(long, default_value = "")]
        context: String,
    },
    /// Show the state of the running conversion daemon.
    DaemonStatus {
        /// Socket path (defaults to `NAYUTA_SOCKET_PATH` or the per-user desktop path).
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Emit JSON instead of human-readable text.
        #[arg(long)]
        json: bool,
    },
    /// Inspect or edit the daemon's user dictionary.
    UserDict {
        #[command(subcommand)]
        action: UserDictAction,
        /// Socket path (defaults to `NAYUTA_SOCKET_PATH` or the per-user desktop path).
        #[arg(long, global = true)]
        socket: Option<PathBuf>,
    },
    /// Batch-convert a JSONL/plain-text input and report p50/p95 latency.
    Parity {
        /// Input file: JSONL `{"reading": "...", "context": "..."}` or one reading per line.
        #[arg(long)]
        input: PathBuf,
        /// Assets directory.
        #[arg(long)]
        assets: Option<PathBuf>,
        /// Data directory.
        #[arg(long)]
        data: Option<PathBuf>,
        /// Print only the summary, not every conversion.
        #[arg(long)]
        quiet: bool,
    },
}

#[derive(Debug, Subcommand)]
enum UserDictAction {
    /// Add (or move to the front) a user dictionary entry.
    Add {
        /// Hiragana reading.
        reading: String,
        /// Surface to convert it to.
        surface: String,
    },
    /// Remove a user dictionary entry.
    Remove {
        /// Hiragana reading.
        reading: String,
        /// Surface to remove.
        surface: String,
    },
    /// List every user dictionary entry.
    List,
}

#[derive(Debug, Serialize)]
struct ConvertOutput {
    reading: String,
    context: String,
    candidates: Vec<String>,
    has_scorer: bool,
    has_refiner: bool,
    online_update_count: u64,
    user_dict_len: usize,
}

#[derive(Debug, Serialize)]
struct SegmentOutput {
    start: usize,
    end: usize,
    surface: String,
    candidates: Vec<String>,
    ambiguous: bool,
    ambiguity_score: f32,
}

#[derive(Debug, Serialize)]
struct SegmentsOutput {
    reading: String,
    context: String,
    segments: Vec<SegmentOutput>,
    has_scorer: bool,
    has_refiner: bool,
}

#[derive(Debug, Deserialize)]
struct ParityInput {
    reading: String,
    #[serde(default)]
    context: String,
}

#[derive(Debug, Serialize)]
struct ParityResult {
    reading: String,
    context: String,
    best: String,
    candidates: Vec<String>,
    elapsed_us: u128,
}

fn load(assets: Option<PathBuf>, data: Option<PathBuf>) -> Result<NayutaEngine, String> {
    let engine = open_engine(assets.as_deref(), data.as_deref())
        .map_err(|e| format!("failed to open engine: {e}"))?;
    eprintln!(
        "engine: assets={} data={} scorer={} refiner={} user_dict={} updates={}",
        engine.assets_dir().display(),
        engine.data_dir().display(),
        engine.has_scorer(),
        engine.has_refiner(),
        engine.user_dict_len(),
        engine.online_update_count(),
    );
    Ok(engine)
}

fn to_segment_output(segments: &[Segment]) -> Vec<SegmentOutput> {
    segments
        .iter()
        .map(|segment| SegmentOutput {
            start: segment.start,
            end: segment.end,
            surface: segment
                .candidates
                .first()
                .cloned()
                .unwrap_or_else(String::new),
            candidates: segment.candidates.clone(),
            ambiguous: segment.ambiguous,
            ambiguity_score: segment.ambiguity_score,
        })
        .collect()
}

fn print_segments(segments: &[SegmentOutput]) {
    for (i, segment) in segments.iter().enumerate() {
        let flag = if segment.ambiguous { " ambiguous" } else { "" };
        println!(
            "[{i}] {}..{} {}{} score={:.3}",
            segment.start, segment.end, segment.surface, flag, segment.ambiguity_score
        );
        println!("    {}", segment.candidates.join(" / "));
    }
}

fn cmd_convert(
    text: String,
    context: String,
    assets: Option<PathBuf>,
    data: Option<PathBuf>,
    json: bool,
) -> Result<(), String> {
    let engine = load(assets, data)?;
    let started = Instant::now();
    let candidates = engine.convert(&text, &context);
    let elapsed = started.elapsed();
    if json {
        let payload = ConvertOutput {
            reading: text,
            context,
            candidates,
            has_scorer: engine.has_scorer(),
            has_refiner: engine.has_refiner(),
            online_update_count: engine.online_update_count(),
            user_dict_len: engine.user_dict_len(),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    match candidates.split_first() {
        Some((best, rest)) => {
            println!("{best}");
            for candidate in rest {
                println!("  {candidate}");
            }
        }
        None => {
            println!("{text}");
        }
    }
    eprintln!("convert: {} candidate(s) in {:.1}ms", candidates.len(), elapsed.as_secs_f64() * 1e3);
    Ok(())
}

fn cmd_segments(
    text: String,
    context: String,
    assets: Option<PathBuf>,
    data: Option<PathBuf>,
    json: bool,
) -> Result<(), String> {
    let engine = load(assets, data)?;
    let started = Instant::now();
    let segments = engine.segments(&text, &context);
    let elapsed = started.elapsed();
    let outputs = to_segment_output(&segments);
    if json {
        let payload = SegmentsOutput {
            reading: text,
            context,
            segments: outputs,
            has_scorer: engine.has_scorer(),
            has_refiner: engine.has_refiner(),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    print_segments(&outputs);
    eprintln!("segments: {} segment(s) in {:.1}ms", outputs.len(), elapsed.as_secs_f64() * 1e3);
    Ok(())
}

fn cmd_repl(
    assets: Option<PathBuf>,
    data: Option<PathBuf>,
    context: String,
) -> Result<(), String> {
    let engine = load(assets, data)?;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    loop {
        print!("> ");
        stdout.flush().map_err(|e| e.to_string())?;
        let mut line = String::new();
        let read = stdin.lock().read_line(&mut line).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if matches!(line, "exit" | "quit" | ":q") {
            break;
        }
        let started = Instant::now();
        let candidates = engine.convert(line, &context);
        let elapsed = started.elapsed().as_secs_f64() * 1e3;
        let best = candidates.first().cloned().unwrap_or_else(|| line.to_string());
        println!("{line} → {best} ({elapsed:.1}ms)");
        if candidates.len() > 1 {
            println!("  {}", candidates[1..].join(" / "));
        }
    }
    Ok(())
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

fn cmd_parity(
    input: PathBuf,
    assets: Option<PathBuf>,
    data: Option<PathBuf>,
    quiet: bool,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&input)
        .map_err(|e| format!("failed to read {}: {e}", input.display()))?;
    let engine = load(assets, data)?;

    let mut items: Vec<ParityInput> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('{') {
            match serde_json::from_str::<ParityInput>(line) {
                Ok(item) => items.push(item),
                Err(e) => return Err(format!("invalid JSONL line: {e}")),
            }
        } else {
            items.push(ParityInput {
                reading: line.to_string(),
                context: String::new(),
            });
        }
    }
    if items.is_empty() {
        return Err(format!("no input lines in {}", input.display()));
    }

    let mut latencies: Vec<f64> = Vec::with_capacity(items.len());
    for item in &items {
        let started = Instant::now();
        let candidates = engine.convert(&item.reading, &item.context);
        let elapsed_us = started.elapsed().as_micros();
        latencies.push(elapsed_us as f64 / 1000.0);
        let best = candidates
            .first()
            .cloned()
            .unwrap_or_else(|| item.reading.clone());
        if !quiet {
            let result = ParityResult {
                reading: item.reading.clone(),
                context: item.context.clone(),
                best,
                candidates,
                elapsed_us,
            };
            println!("{}", serde_json::to_string(&result).map_err(|e| e.to_string())?);
        }
    }

    latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mean = latencies.iter().sum::<f64>() / latencies.len() as f64;
    println!(
        "parity: n={} p50={:.2}ms p95={:.2}ms mean={:.2}ms max={:.2}ms scorer={} refiner={}",
        latencies.len(),
        percentile(&latencies, 0.50),
        percentile(&latencies, 0.95),
        mean,
        latencies.last().copied().unwrap_or(0.0),
        engine.has_scorer(),
        engine.has_refiner()
    );
    Ok(())
}

fn daemon_client(socket: Option<PathBuf>) -> Result<NayutaClient, String> {
    let mut config = ClientConfig {
        auto_spawn: false,
        ..ClientConfig::default()
    };
    if let Some(socket) = socket {
        config.endpoint = socket.to_string_lossy().into_owned();
    }
    NayutaClient::connect(config).map_err(|e| format!("{e} (is nayuta-daemon running?)"))
}

fn status_name(status: EngineStatus) -> &'static str {
    match status {
        EngineStatus::Loading => "loading",
        EngineStatus::Ready => "ready",
        EngineStatus::Degraded => "degraded",
        EngineStatus::Failed => "failed",
    }
}

#[derive(Debug, Serialize)]
struct DaemonStatusOutput {
    endpoint: String,
    engine_status: String,
    has_scorer: bool,
    has_refiner: bool,
    online_updates: u64,
    user_dict_entries: usize,
    daemon_pid: u32,
    protocol_version: u32,
}

fn cmd_daemon_status(socket: Option<PathBuf>, json: bool) -> Result<(), String> {
    let mut client = daemon_client(socket)?;
    let status = client.status().map_err(|e| e.to_string())?;
    let hello = client.hello_info();
    let output = DaemonStatusOutput {
        endpoint: client.endpoint().to_string(),
        engine_status: status_name(status.engine_status).to_string(),
        has_scorer: status.has_scorer,
        has_refiner: status.has_refiner,
        online_updates: status.online_updates,
        user_dict_entries: status.user_dict_entries,
        daemon_pid: hello.daemon_pid,
        protocol_version: hello.protocol_version,
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    println!("endpoint:      {}", output.endpoint);
    println!("pid:           {}", output.daemon_pid);
    println!("protocol:      v{}", output.protocol_version);
    println!("engine:        {}", output.engine_status);
    println!("scorer:        {}", output.has_scorer);
    println!("refiner:       {}", output.has_refiner);
    println!("online update: {}", output.online_updates);
    println!("user dict:     {} entries", output.user_dict_entries);
    Ok(())
}

fn cmd_user_dict(action: UserDictAction, socket: Option<PathBuf>) -> Result<(), String> {
    let mut client = daemon_client(socket)?;
    match action {
        UserDictAction::Add { reading, surface } => {
            match client
                .user_dict_add(&reading, &surface)
                .map_err(|e| e.to_string())?
            {
                Response::Ok => println!("added\t{reading}\t{surface}"),
                Response::Error { message } => return Err(message),
                other => return Err(format!("unexpected response: {other:?}")),
            }
        }
        UserDictAction::Remove { reading, surface } => {
            match client
                .user_dict_remove(&reading, &surface)
                .map_err(|e| e.to_string())?
            {
                Response::Ok => println!("removed\t{reading}\t{surface}"),
                Response::Error { message } => return Err(message),
                other => return Err(format!("unexpected response: {other:?}")),
            }
        }
        UserDictAction::List => {
            for (reading, surface) in client.user_dict_list().map_err(|e| e.to_string())? {
                println!("{reading}\t{surface}");
            }
        }
    }
    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .without_time()
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let result = match cli.command {
        Command::Convert {
            text,
            context,
            assets,
            data,
            json,
        } => cmd_convert(text, context, assets, data, json),
        Command::Segments {
            text,
            context,
            assets,
            data,
            json,
        } => cmd_segments(text, context, assets, data, json),
        Command::Repl {
            assets,
            data,
            context,
        } => cmd_repl(assets, data, context),
        Command::DaemonStatus { socket, json } => cmd_daemon_status(socket, json),
        Command::UserDict { action, socket } => cmd_user_dict(action, socket),
        Command::Parity {
            input,
            assets,
            data,
            quiet,
        } => cmd_parity(input, assets, data, quiet),
    };
    if let Err(message) = result {
        eprintln!("error: {message}");
        std::process::exit(1);
    }
}
