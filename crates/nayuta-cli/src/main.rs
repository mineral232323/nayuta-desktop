//! `nayuta-cli`: conversion, segmentation, REPL and parity harness for `nayuta-engine`.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use clap::{Parser, Subcommand};
use nayuta_client::{ClientConfig, NayutaClient};
use nayuta_engine::{open_engine, Converter, NayutaEngine, Segment};
use nayuta_proto::{default_config_path, AutoEnglishConfig, EngineStatus, Response};
use nayuta_updater::{apply_update, check_for_updates, UpdaterConfig};
use serde::{Deserialize, Serialize};

#[derive(Debug, Parser)]
#[command(
    name = "nayuta-cli",
    version = nayuta_proto::VERSION,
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
        /// Already-confirmed text following the reading (stage-2 right context).
        #[arg(long, default_value = "")]
        right_context: String,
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
        /// Already-confirmed text following the reading (stage-2 right context).
        #[arg(long, default_value = "")]
        right_context: String,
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
    /// Inspect or update live daemon configuration (`config.toml`).
    Config {
        #[command(subcommand)]
        action: ConfigAction,
        /// Socket path (defaults to `NAYUTA_SOCKET_PATH` or the per-user desktop path).
        #[arg(long, global = true)]
        socket: Option<PathBuf>,
    },
    /// Reset the daemon's online-learning weights.
    ResetLearning {
        /// Socket path (defaults to `NAYUTA_SOCKET_PATH` or the per-user desktop path).
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Export or import online-learning weights (`online_learner.json`).
    Learning {
        #[command(subcommand)]
        action: LearningAction,
        /// Socket path (defaults to `NAYUTA_SOCKET_PATH` or the per-user desktop path).
        #[arg(long, global = true)]
        socket: Option<PathBuf>,
    },
    /// Check GitHub Releases for a newer version and optionally install it.
    Update {
        /// Check for updates without downloading or installing anything (default when `--apply` is unset).
        #[arg(long)]
        check: bool,
        /// Download, verify SHA-256, and apply the latest release for this install type.
        #[arg(long)]
        apply: bool,
        /// Override whether GitHub pre-releases are considered (`true` or `false`).
        #[arg(long)]
        prerelease: Option<bool>,
        /// Emit JSON instead of human-readable text.
        #[arg(long)]
        json: bool,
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
    /// Export the user dictionary as TSV (`reading\tsurface`).
    Export {
        /// Write to a file instead of stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Import `reading\tsurface` TSV entries from a file.
    Import {
        /// Path to the TSV file.
        file: PathBuf,
    },
    /// Remove every entry from the user dictionary.
    Clear,
}

#[derive(Debug, Subcommand)]
enum LearningAction {
    /// Export `online_learner.json`.
    Export {
        /// Write to a file instead of stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Import `online_learner.json` from a file.
    Import {
        /// Path to the JSON file.
        file: PathBuf,
    },
    /// Reset online-learning weights to zero.
    Reset,
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Print the current daemon configuration.
    Show {
        /// Emit JSON instead of key-value text.
        #[arg(long)]
        json: bool,
    },
    /// Print the default `config.toml` path.
    Path,
    /// Update one configuration key and persist to `config.toml`.
    Set {
        /// Key (`live_conversion`, `live_conversion_ms`, `shift_latin`, `auto_english`,
        /// `auto_return_to_japanese`, `online_learning`, `auto_user_dict`,
        /// `english_conversion`, `surface_refiner`, `ambiguous_focus`,
        /// `live_ambiguous_candidates`, `auto_update_check`, `include_prereleases`,
        /// `intra_threads`).
        key: String,
        /// New value.
        value: String,
    },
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
    right_context: String,
    assets: Option<PathBuf>,
    data: Option<PathBuf>,
    json: bool,
) -> Result<(), String> {
    let engine = load(assets, data)?;
    let started = Instant::now();
    let candidates = engine.convert_with_right_context(&text, &context, &right_context);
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
    right_context: String,
    assets: Option<PathBuf>,
    data: Option<PathBuf>,
    json: bool,
) -> Result<(), String> {
    let engine = load(assets, data)?;
    let started = Instant::now();
    let segments = engine.segments_with_right_context(&text, &context, &right_context);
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
        UserDictAction::Export { output } => {
            let tsv = client.user_dict_export().map_err(|e| e.to_string())?;
            write_or_print(output, &tsv)?;
        }
        UserDictAction::Import { file } => {
            let tsv = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
            let added = client.user_dict_import(&tsv).map_err(|e| e.to_string())?;
            println!("imported {added} new user dictionary entries");
        }
        UserDictAction::Clear => {
            client.user_dict_clear().map_err(|e| e.to_string())?;
            println!("user dictionary cleared");
        }
    }
    Ok(())
}

fn write_or_print(output: Option<PathBuf>, text: &str) -> Result<(), String> {
    if let Some(path) = output {
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        println!("wrote {}", path.display());
    } else {
        print!("{text}");
    }
    Ok(())
}

fn parse_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        _ => Err(format!("invalid boolean `{raw}` (expected true|false)")),
    }
}

fn cmd_config(action: ConfigAction, socket: Option<PathBuf>) -> Result<(), String> {
    match action {
        ConfigAction::Path => {
            println!("{}", default_config_path().display());
            Ok(())
        }
        ConfigAction::Show { json } => {
            let mut client = daemon_client(socket)?;
            let cfg = client.get_config().map_err(|e| e.to_string())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?
                );
            } else {
                println!("config_path:               {}", default_config_path().display());
                println!("live_conversion:           {}", cfg.live_conversion);
                println!("live_conversion_ms:        {}", cfg.live_conversion_ms);
                println!("shift_latin:               {}", cfg.shift_latin);
                println!("auto_english:              {}", cfg.auto_english.as_str());
                println!("auto_return_to_japanese:   {}", cfg.auto_return_to_japanese);
                println!("online_learning:           {}", cfg.online_learning);
                println!("auto_user_dict:            {}", cfg.auto_user_dict);
                println!("english_conversion:        {}", cfg.english_conversion);
                println!("surface_refiner:           {}", cfg.surface_refiner);
                println!("ambiguous_focus:           {}", cfg.ambiguous_focus);
                println!("live_ambiguous_candidates: {}", cfg.live_ambiguous_candidates);
                println!("auto_update_check:         {}", cfg.auto_update_check);
                println!("include_prereleases:       {}", cfg.include_prereleases);
                println!("intra_threads:             {}", cfg.intra_threads);
            }
            Ok(())
        }
        ConfigAction::Set { key, value } => {
            let mut client = daemon_client(socket)?;
            let mut cfg = client.get_config().map_err(|e| e.to_string())?;
            match key.as_str() {
                "live_conversion" => cfg.live_conversion = parse_bool(&value)?,
                "live_conversion_ms" => {
                    cfg.live_conversion_ms = value
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| format!("invalid integer `{value}`"))?;
                }
                "shift_latin" => cfg.shift_latin = parse_bool(&value)?,
                "auto_english" => {
                    cfg.auto_english = AutoEnglishConfig::parse(&value).ok_or_else(|| {
                        format!("invalid auto_english `{value}` (expected auto|candidates|off)")
                    })?;
                }
                "auto_return_to_japanese" => cfg.auto_return_to_japanese = parse_bool(&value)?,
                "online_learning" => cfg.online_learning = parse_bool(&value)?,
                "auto_user_dict" => cfg.auto_user_dict = parse_bool(&value)?,
                "english_conversion" => cfg.english_conversion = parse_bool(&value)?,
                "surface_refiner" => cfg.surface_refiner = parse_bool(&value)?,
                "ambiguous_focus" => cfg.ambiguous_focus = parse_bool(&value)?,
                "live_ambiguous_candidates" => cfg.live_ambiguous_candidates = parse_bool(&value)?,
                "auto_update_check" => cfg.auto_update_check = parse_bool(&value)?,
                "include_prereleases" => cfg.include_prereleases = parse_bool(&value)?,
                "intra_threads" => {
                    cfg.intra_threads = value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| format!("invalid integer `{value}`"))?;
                }
                other => {
                    return Err(format!("unknown config key `{other}`"));
                }
            }
            let saved = client.set_config(&cfg).map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&saved).map_err(|e| e.to_string())?
            );
            Ok(())
        }
    }
}

fn cmd_reset_learning(socket: Option<PathBuf>) -> Result<(), String> {
    let mut client = daemon_client(socket)?;
    client.reset_learning().map_err(|e| e.to_string())?;
    println!("online learning weights reset");
    Ok(())
}

fn cmd_learning(action: LearningAction, socket: Option<PathBuf>) -> Result<(), String> {
    let mut client = daemon_client(socket)?;
    match action {
        LearningAction::Export { output } => {
            let json = client.learning_export().map_err(|e| e.to_string())?;
            let formatted = if json.ends_with('\n') {
                json
            } else {
                format!("{json}\n")
            };
            write_or_print(output, &formatted)?;
        }
        LearningAction::Import { file } => {
            let json = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
            let updates = client.learning_import(&json).map_err(|e| e.to_string())?;
            println!("imported online learner state (updateCount = {updates})");
        }
        LearningAction::Reset => {
            client.reset_learning().map_err(|e| e.to_string())?;
            println!("online learning weights reset");
        }
    }
    Ok(())
}

fn cmd_update(
    check_only: bool,
    apply: bool,
    prerelease: Option<bool>,
    json: bool,
) -> Result<(), String> {
    let include_prereleases = prerelease.unwrap_or_else(|| {
        let cfg_path = default_config_path();
        std::fs::read_to_string(cfg_path)
            .ok()
            .and_then(|s| toml::from_str::<nayuta_proto::NayutaConfig>(&s).ok())
            .map(|c| c.include_prereleases)
            .unwrap_or(true)
    });
    let cfg = UpdaterConfig::from_env(include_prereleases);
    let check = check_for_updates(&cfg).map_err(|e| e.to_string())?;

    if !apply || check_only {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&check).map_err(|e| e.to_string())?
            );
            return Ok(());
        }
        println!("current version: {}", check.current_version);
        println!("install kind:    {:?}", check.install_kind);
        match &check.latest {
            Some(rel) => {
                println!("latest release:  {} ({})", rel.tag_name, rel.html_url);
                println!("update available: {}", check.update_available);
                if let Some(asset) = &check.recommended_asset {
                    println!("asset:           {}", asset.name);
                }
                if check.update_available {
                    println!("run `nayuta-cli update --apply` to download and install.");
                }
            }
            None => println!("latest release:  none found"),
        }
        return Ok(());
    }

    let outcome = apply_update(&check, false).map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    println!("{}", outcome.message);
    if let Some(hint) = outcome.command_hint {
        println!("next: {hint}");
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
            right_context,
            assets,
            data,
            json,
        } => cmd_convert(text, context, right_context, assets, data, json),
        Command::Segments {
            text,
            context,
            right_context,
            assets,
            data,
            json,
        } => cmd_segments(text, context, right_context, assets, data, json),
        Command::Repl {
            assets,
            data,
            context,
        } => cmd_repl(assets, data, context),
        Command::DaemonStatus { socket, json } => cmd_daemon_status(socket, json),
        Command::UserDict { action, socket } => cmd_user_dict(action, socket),
        Command::Config { action, socket } => cmd_config(action, socket),
        Command::ResetLearning { socket } => cmd_reset_learning(socket),
        Command::Learning { action, socket } => cmd_learning(action, socket),
        Command::Update {
            check,
            apply,
            prerelease,
            json,
        } => cmd_update(check, apply, prerelease, json),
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
