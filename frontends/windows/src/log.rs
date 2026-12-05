//! Minimal, dependency-free `tracing` subscriber for the TSF DLL.
//!
//! A TSF DLL is loaded into arbitrary host processes and has no console, so `tracing` events would
//! otherwise disappear. This module installs one global subscriber that writes every event to
//!
//! - `%LOCALAPPDATA%\nayuta\tsf.log` (parent directory created on demand), or
//! - `%TEMP%\nayuta-tsf.log` if that path cannot be opened, and
//! - the debugger via `OutputDebugStringW` (visible in Sysinternals DebugView).
//!
//! Every line is `timestamp [pid] LEVEL target: fields`, flushed immediately so a crashing host
//! application still leaves the log behind. Logging must never take the host down, so all IO
//! errors are ignored and an event that panics while formatting is swallowed.
//!
//! Initialization is once-only through [`init`], called from `DllGetClassObject` and from
//! `NayutaTextService::activate` — never from `DllMain`, which runs under the loader lock where
//! opening files (or taking any non-trivial lock) can deadlock the whole process.
//!
//! The verbosity can be overridden with `NAYUTA_TSF_LOG` (`error`, `warn`, `info`, `debug`,
//! `trace`); the default is `info`, which keeps `tsf.log` small during normal typing while still
//! recording activation, toggles and daemon problems. Set `NAYUTA_TSF_LOG=debug` to see the
//! per-key routing decisions.

use std::fmt;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, Once};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};
use windows::core::HSTRING;
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// Name of the environment variable that overrides the log level.
const LEVEL_ENV: &str = "NAYUTA_TSF_LOG";

/// Most verbose level that is written: 1 = error … 5 = trace, 0 = nothing.
static MAX_LEVEL: AtomicU8 = AtomicU8::new(3);

/// Guards the one-time subscriber installation.
static INIT: Once = Once::new();

/// Log file state; opened lazily so `init` never runs inside the loader lock.
static WRITER: Mutex<Option<Writer>> = Mutex::new(None);

/// Installs the global subscriber exactly once.
///
/// Safe to call from any thread and any number of times; later calls do nothing.
pub fn init() {
    INIT.call_once(|| {
        MAX_LEVEL.store(level_from_env(), Ordering::Relaxed);
        if tracing::subscriber::set_global_default(LogSubscriber).is_err() {
            // Another component (or a debug harness) owns the subscriber; report it once, and only
            // through the debugger, since we no longer see tracing events.
            emit(
                Level::WARN,
                "nayuta_tsf::log",
                "a global tracing subscriber is already installed; nayuta_tsf events go there",
            );
            return;
        }
        let path = writer_path();
        let shown = path.as_deref().map_or_else(
            || "<unavailable>".to_string(),
            |path| path.display().to_string(),
        );
        emit(
            Level::INFO,
            "nayuta_tsf::log",
            &format!(
                "nayuta_tsf logging started (pid {}, log {}, max level {})",
                std::process::id(),
                shown,
                level_name_from_rank(max_level())
            ),
        );
    });
}

/// `%LOCALAPPDATA%\nayuta\tsf.log`, then `%TEMP%\nayuta-tsf.log`, then an unsaved writer.
struct Writer {
    file: Option<File>,
    path: Option<PathBuf>,
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writer").field("path", &self.path).finish()
    }
}

/// `tracing` subscriber that formats one line per event and appends it to [`Writer`].
#[derive(Debug)]
struct LogSubscriber;

impl Subscriber for LogSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        allowed(*metadata.level())
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        // Spans are not rendered; a single shared id keeps the interface satisfied without state.
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        // A `Debug` implementation inside a field must not unwind into the host application.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut fields = Fields::default();
            event.record(&mut fields);
            let metadata = event.metadata();
            let level = *metadata.level();
            emit(level, metadata.target(), &fields.out);
        }));
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// Collects event fields into one line; `message` is written bare, the rest as `name=value`.
#[derive(Debug, Default)]
struct Fields {
    out: String,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if !self.out.is_empty() {
            self.out.push(' ');
        }
        if field.name() == "message" {
            self.out.push_str(value);
        } else {
            let _ = write!(self.out, "{}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            if !self.out.is_empty() {
                self.out.push(' ');
            }
            let _ = write!(self.out, "{value:?}");
        } else {
            if !self.out.is_empty() {
                self.out.push(' ');
            }
            let _ = write!(self.out, "{}={value:?}", field.name());
        }
    }
}

/// Writes one already-formatted event line to the file and the debugger.
fn emit(level: Level, target: &str, body: &str) {
    if !allowed(level) {
        return;
    }
    let line = format!(
        "{} [{}] {:<5} {}: {}\r\n",
        timestamp(),
        std::process::id(),
        level_name(level),
        target,
        body
    );

    {
        let mut guard = lock();
        let writer = guard.get_or_insert_with(open_writer);
        if let Some(file) = writer.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    // Windows debugger output; an unavailable debugger is simply not an error.
    let wide = HSTRING::from(line.trim_end_matches("\r\n"));
    unsafe { OutputDebugStringW(&wide) };
}

fn lock() -> MutexGuard<'static, Option<Writer>> {
    // A panic while the writer was locked must not disable logging; recover the file handle.
    WRITER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn open_writer() -> Writer {
    let primary = local_app_data_path();
    if let Some(writer) = open_at(primary) {
        return writer;
    }
    let fallback = temp_path();
    if let Some(writer) = open_at(fallback.clone()) {
        return writer;
    }
    Writer {
        file: None,
        path: fallback,
    }
}

fn open_at(path: Option<PathBuf>) -> Option<Writer> {
    let path = path?;
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return None;
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    Some(Writer {
        file: Some(file),
        path: Some(path),
    })
}

fn local_app_data_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("nayuta").join("tsf.log"))
}

fn temp_path() -> Option<PathBuf> {
    let base = std::env::var_os("TEMP")
        .or_else(|| std::env::var_os("TMP"))
        .or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(base).join("nayuta-tsf.log"))
}

/// The log file the writer holds (or tried to open), for diagnostics.
fn writer_path() -> Option<PathBuf> {
    let mut guard = lock();
    guard.get_or_insert_with(open_writer).path.clone()
}

fn max_level() -> u8 {
    MAX_LEVEL.load(Ordering::Relaxed)
}

fn allowed(level: Level) -> bool {
    let threshold = max_level();
    threshold != 0 && rank(level) <= threshold
}

/// Verbosity rank: more verbose levels have larger numbers.
fn rank(level: Level) -> u8 {
    match level {
        Level::ERROR => 1,
        Level::WARN => 2,
        Level::INFO => 3,
        Level::DEBUG => 4,
        Level::TRACE => 5,
    }
}

fn level_from_env() -> u8 {
    std::env::var(LEVEL_ENV).map_or(3, |value| parse_level(&value))
}

fn parse_level(value: &str) -> u8 {
    match value.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => 0,
        "error" => 1,
        "warn" | "warning" => 2,
        "info" => 3,
        "debug" => 4,
        "trace" => 5,
        // An unrecognised value keeps diagnostics on rather than silently muting them.
        _ => 4,
    }
}

fn level_name_from_rank(rank: u8) -> &'static str {
    match rank {
        0 => "off",
        1 => "error",
        2 => "warn",
        3 => "info",
        5 => "trace",
        _ => "debug",
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARN",
        Level::INFO => "INFO",
        Level::DEBUG => "DEBUG",
        Level::TRACE => "TRACE",
    }
}

/// Local wall-clock timestamp `YYYY-MM-DD HH:MM:SS.mmm` for the log prefix.
fn timestamp() -> String {
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_ordered_from_error_to_trace() {
        assert!(rank(Level::ERROR) < rank(Level::WARN));
        assert!(rank(Level::WARN) < rank(Level::INFO));
        assert!(rank(Level::INFO) < rank(Level::DEBUG));
        assert!(rank(Level::DEBUG) < rank(Level::TRACE));
    }

    #[test]
    fn level_names_round_trip_through_the_parser() {
        for (name, level) in [
            ("error", 1),
            ("warn", 2),
            ("info", 3),
            ("debug", 4),
            ("trace", 5),
            ("off", 0),
        ] {
            assert_eq!(parse_level(name), level, "name={name}");
        }
        // Unknown values stay verbose instead of muting diagnostics.
        assert_eq!(parse_level("verbose"), 4);
    }

    #[test]
    fn log_paths_live_under_local_app_data_and_temp() {
        std::env::set_var("LOCALAPPDATA", "C:\\Users\\test\\AppData\\Local");
        std::env::set_var("TEMP", "C:\\Temp");
        assert_eq!(
            local_app_data_path(),
            Some(
                PathBuf::from(r"C:\Users\test\AppData\Local")
                    .join("nayuta")
                    .join("tsf.log")
            )
        );
        assert_eq!(
            temp_path(),
            Some(PathBuf::from(r"C:\Temp").join("nayuta-tsf.log"))
        );
    }

    #[test]
    fn timestamp_has_the_expected_shape() {
        let stamp = timestamp();
        assert_eq!(stamp.len(), 23, "stamp={stamp}");
        assert!(stamp.starts_with(|c: char| c.is_ascii_digit()));
    }
}
