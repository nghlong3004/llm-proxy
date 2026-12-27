//! Read only completed JSONL records from the retained files, oldest first.
use crate::{domain::log::LogEvent, ports::log_repository::LogRepository};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const MAX_LINE: usize = 16 * 1024;

pub struct JsonLogs {
    directory: PathBuf,
    // Keep each descriptor until the next poll to prevent inode reuse on rotation.
    positions: Vec<(File, Metadata, u64)>,
}

impl JsonLogs {
    pub fn new(root: &Path) -> Self {
        Self {
            directory: root.join("logs"),
            positions: Vec::new(),
        }
    }
}

// Resolve display names at query time. Never write names to stderr or the log files.
pub fn account_names(root: &Path) -> HashMap<String, String> {
    #[derive(Deserialize)]
    struct Names {
        accounts: Vec<Label>,
    }
    #[derive(Deserialize)]
    struct Label {
        id: String,
        name: String,
    }

    let Ok(file) = File::open(root.join("accounts.json")) else {
        return HashMap::new();
    };
    let reader = BufReader::new(file.take(8 * 1024 * 1024));
    let Ok(names) = serde_json::from_reader::<_, Names>(reader) else {
        return HashMap::new();
    };
    names
        .accounts
        .into_iter()
        .filter(|label| label.id.len() <= 128 && label.name.len() <= 200)
        .map(|label| (label.id, label.name))
        .collect()
}

#[cfg(unix)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}
#[cfg(not(unix))]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.created().ok() == b.created().ok()
}

impl LogRepository for JsonLogs {
    fn read_new(&mut self, visit: &mut dyn FnMut(LogEvent) -> io::Result<()>) -> io::Result<()> {
        let mut positions = Vec::new();
        for name in ["proxy.2.jsonl", "proxy.1.jsonl", "proxy.jsonl"] {
            let mut file = match File::open(self.directory.join(name)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            let meta = file.metadata()?;
            if !meta.is_file() {
                continue;
            }
            let mut offset = self
                .positions
                .iter()
                .find(|(_, previous, _)| same_file(previous, &meta))
                .map_or(0, |(_, _, offset)| *offset);
            if offset > meta.len() {
                offset = 0;
            }
            if offset < meta.len() {
                file.seek(SeekFrom::Start(offset))?;
                // Snapshot the current length so a busy writer cannot starve a poll.
                let mut input = BufReader::new((&mut file).take(meta.len() - offset));
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let n = input
                        .by_ref()
                        .take(MAX_LINE as u64)
                        .read_until(b'\n', &mut line)?;
                    if n == 0 {
                        break;
                    }
                    if !line.ends_with(b"\n") {
                        // Retry a partial final line on the next poll. Discard oversized records.
                        if n == MAX_LINE {
                            offset += (n + input.skip_until(b'\n')?) as u64;
                            continue;
                        }
                        break;
                    }
                    offset += n as u64;
                    if let Some(event) = parse(&line) {
                        visit(event)?;
                    }
                }
            }
            positions.push((file, meta, offset));
        }
        self.positions = positions;
        Ok(())
    }
}

fn parse(line: &[u8]) -> Option<LogEvent> {
    // Some historical records have NUL padding before the opening brace.
    let start = line.iter().position(|&byte| byte != 0)?;
    let mut value: Value = serde_json::from_slice(&line[start..]).ok()?;
    let record = value.as_object_mut()?;
    if let Some(Value::Object(fields)) = record.remove("fields") {
        record.extend(fields);
    }
    let field = |key: &str| {
        record
            .get(key)?
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned)
    };
    match record.get("event")?.as_str()? {
        "upstream_attempt" => Some(LogEvent::Dispatch {
            request_id: field("request_id")?,
            account_id: field("account_id")
                .or_else(|| (record.get("endpoint")? == "chat_completions").then(String::new))?,
            provider: field("provider")?,
            actual_model: field("actual_model"),
            transport: field("transport"),
            endpoint: field("endpoint"),
            reasoning_effort: field("reasoning_effort"),
            request_purpose: field("request_purpose"),
        }),
        "provider_attempt_finished" => Some(LogEvent::Attempt {
            request_id: field("request_id")?,
            provider: field("provider")?,
            attempt: serde_json::from_value(value).ok()?,
        }),
        "request_completed"
        | "request_incomplete"
        | "request_cancelled"
        | "request_failed"
        | "request_validation_failed"
        | "websocket_warmup" => {
            field("request_id")?;
            Some(LogEvent::Terminal(serde_json::from_value(value).ok()?))
        }
        _ => None,
    }
}
