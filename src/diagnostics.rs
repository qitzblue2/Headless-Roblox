//! Logging and resource measurement.

use std::fs::File;
use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{Context, Result};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber, level_filters::LevelFilter, span};

use crate::config::LogLevel;
use crate::ui::Output;

/// Writes `[LEVEL] message` to the terminal and, optionally, to a file.
///
/// Only RCC's own events are logged. Libraries are excluded because HTTP
/// libraries may log headers, and those carry credentials.
struct Logger {
    level: Level,
    output: Output,
    file: Option<Mutex<File>>,
}

pub fn start_logging(level: LogLevel, file: Option<&str>, output: Output) -> Result<()> {
    let level = match level {
        LogLevel::Error => Level::ERROR,
        LogLevel::Warn => Level::WARN,
        LogLevel::Info => Level::INFO,
        LogLevel::Debug => Level::DEBUG,
    };
    let file = file
        .map(|path| {
            File::options()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("cannot open log file {path}"))
        })
        .transpose()?
        .map(Mutex::new);
    tracing::subscriber::set_global_default(Logger { level, output, file })?;
    Ok(())
}

impl Subscriber for Logger {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        *meta.level() <= self.level && meta.target().starts_with("rcc")
    }
    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::from_level(self.level))
    }
    fn event(&self, event: &Event<'_>) {
        struct Message(String);
        impl Visit for Message {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        let line = format!("[{}] {}", event.metadata().level(), message.0);
        self.output.line(&line);
        if let Some(file) = &self.file {
            let seconds = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(file, "{seconds} {line}");
        }
    }
    // RCC uses events only, no spans.
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

#[derive(Debug, Clone, Copy)]
pub struct Usage {
    pub memory_mb: f64,
    /// Percent of one core, averaged since RCC started.
    pub cpu_average: f64,
}

pub struct Monitor {
    system: System,
    pid: Pid,
    started: Instant,
}

impl Monitor {
    pub fn new() -> Result<Self> {
        let pid = sysinfo::get_current_pid().map_err(anyhow::Error::msg)?;
        Ok(Self { system: System::new()?, pid, started: Instant::now() })
    }

    pub fn measure(&mut self) -> Option<Usage> {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[self.pid]),
            true,
            ProcessRefreshKind::nothing().with_memory().with_cpu().without_tasks(),
        );
        let process = self.system.process(self.pid)?;
        let elapsed = self.started.elapsed().as_millis().max(1) as f64;
        Some(Usage {
            memory_mb: process.memory() as f64 / 1_048_576.0,
            cpu_average: process.accumulated_cpu_time() as f64 / elapsed * 100.0,
        })
    }
}
