//! Join interleaved attempts into one terminal row, then filter and tail.
use crate::{
    domain::log::{LogEntry, LogEvent, LogFilter},
    ports::log_repository::LogRepository,
};
use std::{
    collections::{HashMap, VecDeque},
    io,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_PENDING: usize = 128;
const MAX_ATTEMPTS: usize = 16;
pub const MAX_TAIL: usize = 1000;

#[derive(Default)]
struct Requests {
    // Insertion order lets abandoned IDs age out even after a crash or dropped events.
    pending: VecDeque<LogEntry>,
    names: HashMap<String, String>,
}

impl Requests {
    fn take(&mut self, id: &str) -> Option<LogEntry> {
        let index = self.pending.iter().position(|row| row.request_id == id)?;
        self.pending.remove(index)
    }

    fn begin(&mut self, id: String, provider: String, account: String) -> &mut LogEntry {
        let mut row = self.take(&id).unwrap_or_default();
        row.request_id = id;
        row.provider = Some(provider);
        row.account_name = self.names.get(&account).cloned();
        row.account_id = (!account.is_empty()).then_some(account);
        if self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back_mut(row)
    }

    fn accept(&mut self, event: LogEvent) -> Option<LogEntry> {
        match event {
            LogEvent::Dispatch {
                request_id,
                account_id,
                provider,
                actual_model,
                endpoint,
                transport,
                reasoning_effort,
                request_purpose,
            } => {
                let row = self.begin(request_id, provider, account_id);
                row.actual_model = actual_model;
                row.endpoint = endpoint;
                row.transport = transport;
                row.reasoning_effort = reasoning_effort;
                row.request_purpose = request_purpose;
            }
            LogEvent::Attempt {
                request_id,
                provider,
                mut attempt,
            } => {
                let row = self.begin(request_id, provider, attempt.account_id.clone());
                attempt.account_name = row.account_name.clone();
                if row.attempts.len() == MAX_ATTEMPTS {
                    row.attempts.remove(0);
                }
                row.attempts.push(attempt);
            }
            LogEvent::Terminal(mut row) => {
                if let Some(pending) = self.take(&row.request_id) {
                    row.provider = pending.provider.or(row.provider);
                    row.account_id = pending.account_id.or(row.account_id);
                    row.account_name = pending.account_name;
                    row.actual_model = pending.actual_model.or(row.actual_model);
                    row.transport = pending.transport.or(row.transport);
                    row.reasoning_effort = pending.reasoning_effort.or(row.reasoning_effort);
                    row.endpoint = pending.endpoint.or(row.endpoint);
                    row.request_purpose = pending.request_purpose.or(row.request_purpose);
                    row.attempts = pending.attempts;
                }
                if row.route.as_deref() == Some("anthropic_count_tokens") {
                    row.request_purpose = Some("count_tokens".into());
                } else if row.endpoint.as_deref() == Some("search") {
                    row.request_purpose = Some("search".into());
                }
                return Some(*row);
            }
        }
        None
    }
}

fn matches(filter: &LogFilter, row: &LogEntry) -> bool {
    let exact = |wanted: &Option<String>, value: Option<&String>| {
        wanted.is_none() || wanted.as_ref() == value
    };
    (!filter.errors || matches!(row.level.as_str(), "WARN" | "ERROR"))
        && exact(&filter.request_id, Some(&row.request_id))
        && filter
            .client
            .as_deref()
            .is_none_or(|client| client == row.client.as_deref().unwrap_or("unknown"))
        && exact(&filter.provider, row.provider.as_ref())
        && (exact(&filter.model, row.requested_model.as_ref())
            || exact(&filter.model, row.actual_model.as_ref()))
        && filter.account.as_ref().is_none_or(|account| {
            row.account_id.as_ref() == Some(account)
                || row.account_name.as_ref() == Some(account)
                || row
                    .attempts
                    .iter()
                    .any(|a| a.account_id == *account || a.account_name.as_ref() == Some(account))
        })
        && filter.since.is_none_or(|since| {
            OffsetDateTime::parse(&row.timestamp, &Rfc3339)
                .is_ok_and(|time| time.unix_timestamp() >= since)
        })
}

pub struct LogQuery<R> {
    reader: R,
    requests: Requests,
    filter: LogFilter,
}

impl<R: LogRepository> LogQuery<R> {
    pub fn new(reader: R, names: HashMap<String, String>, filter: LogFilter) -> Self {
        Self {
            reader,
            requests: Requests {
                names,
                ..Default::default()
            },
            filter,
        }
    }

    pub fn tail(&mut self, limit: usize) -> io::Result<VecDeque<LogEntry>> {
        let limit = limit.min(MAX_TAIL);
        let mut rows = VecDeque::new();
        self.poll(|row| {
            if limit > 0 {
                if rows.len() == limit {
                    rows.pop_front();
                }
                rows.push_back(row);
            }
            Ok(())
        })?;
        Ok(rows)
    }

    pub fn poll(&mut self, mut visit: impl FnMut(LogEntry) -> io::Result<()>) -> io::Result<()> {
        self.reader.read_new(&mut |event| {
            if let Some(row) = self.requests.accept(event)
                && matches(&self.filter, &row)
            {
                visit(row)?;
            }
            Ok(())
        })
    }
}
