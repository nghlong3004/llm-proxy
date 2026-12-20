//! Bounded metadata logging. Never attach request bodies or credential values.
pub(crate) mod format;
mod reader;
pub use reader::{JsonLogs, account_names};
mod rotation;
pub use rotation::RotatingFile;

use anyhow::{Context, Result};
use std::{
    io::{self, Write},
    path::Path,
};
use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};

/// File I/O runs on tracing-appender's worker; the guard flushes on shutdown.
pub fn initialize(state_dir: &Path, level: &str) -> Result<WorkerGuard> {
    let level: tracing::level_filters::LevelFilter = level.parse().context("Invalid log_level")?;
    let writer = RotatingFile::new(&state_dir.join("logs"), 10 * 1024 * 1024)?;
    let (writer, guard) = NonBlockingBuilder::default()
        .buffered_lines_limit(1024)
        .lossy(true)
        .thread_name("proxy-log-writer")
        .finish(ConsoleAndFile(writer));
    tracing_subscriber::fmt()
        .with_ansi(false)
        .event_format(format::JsonLog)
        .with_env_filter(format!("off,llm_proxy={level}"))
        .with_writer(writer)
        .try_init()
        .map_err(|_| anyhow::anyhow!("Cannot initialize proxy logging"))?;
    Ok(guard)
}

// Both sinks run on the background worker, including stderr when redirected to disk.
struct ConsoleAndFile(RotatingFile);
impl Write for ConsoleAndFile {
    fn write(&mut self, record: &[u8]) -> io::Result<usize> {
        let file_result = self.0.write_all(record);
        let console_result = std::io::stderr().write_all(record);
        file_result?;
        console_result?;
        Ok(record.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        std::io::stderr().flush()?;
        self.0.flush()
    }
}
