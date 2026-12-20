//! Presentation only. The same cursor and filters can serve another consumer.
use super::usage::terminal;
use crate::{
    application::logs::MAX_TAIL,
    bootstrap,
    domain::log::{LogEntry, LogFilter},
};
use clap::Args;
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    time::Duration,
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

#[derive(Args)]
pub(super) struct LogArgs {
    /// Keep reading through rotation and proxy restarts.
    #[arg(short, long)]
    follow: bool,
    /// Last N matching requests (0 to 1000).
    #[arg(
        short = 'n',
        long,
        default_value_t = 50,
        value_parser = clap::value_parser!(u64).range(0..=MAX_TAIL as u64)
    )]
    tail: u64,
    /// Relative duration (30s, 15m, 1h, 2d).
    #[arg(long, value_parser = since)]
    since: Option<i64>,
    /// Filter by client (claude, codex or unknown).
    #[arg(long, value_parser = client)]
    client: Option<String>,
    #[arg(long)]
    provider: Option<String>,
    /// Match the requested or actual model ID.
    #[arg(long)]
    model: Option<String>,
    /// Match the full account ID or current name, including earlier attempts.
    #[arg(long)]
    account: Option<String>,
    #[arg(long)]
    request_id: Option<String>,
    /// Only requests ending in WARN or ERROR.
    #[arg(long)]
    errors: bool,
    /// Include IDs, timing, token usage and individual attempts.
    #[arg(short, long, conflicts_with = "json")]
    verbose: bool,
    /// Print one structured record per request.
    #[arg(long)]
    json: bool,
}

fn client(s: &str) -> Result<String, String> {
    match s {
        "claude" | "claude_code" => Ok("claude_code".into()),
        "codex" | "codex_cli" => Ok("codex_cli".into()),
        "unknown" => Ok("unknown".into()),
        _ => Err("expected claude, codex or unknown".into()),
    }
}

fn since(raw: &str) -> Result<i64, String> {
    let error = "expected a duration such as 30s, 15m, 1h or 2d";
    let (count, suffix) = raw
        .split_at_checked(raw.len().saturating_sub(1))
        .ok_or(error)?;
    let unit = match suffix {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(error.into()),
    };
    let seconds = count
        .parse::<i64>()
        .ok()
        .filter(|&n| n >= 0)
        .and_then(|n| n.checked_mul(unit))
        .ok_or(error)?;
    Ok(OffsetDateTime::now_utc().unix_timestamp() - seconds)
}

pub(super) async fn run(root: Option<PathBuf>, args: LogArgs) -> anyhow::Result<()> {
    let filter = LogFilter {
        since: args.since,
        client: args.client,
        provider: args.provider,
        model: args.model,
        account: args.account,
        request_id: args.request_id,
        errors: args.errors,
    };
    let display = Display {
        json: args.json,
        verbose: args.verbose,
        color: io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    };
    let mut query =
        tokio::task::spawn_blocking(move || bootstrap::log_query(root, filter)).await??;
    let mut first = true;
    loop {
        let result = tokio::task::spawn_blocking(move || {
            let mut out = io::stdout().lock();
            if first {
                let rows = query.tail(args.tail as usize)?;
                if !display.json {
                    writeln!(
                        out,
                        "{:<8}  {:<11}  {:<10}  {:<33}  {:<16}  {:>8}  STATUS",
                        "TIME", "CLIENT", "PROVIDER", "MODEL", "ACCOUNT", "LATENCY"
                    )?;
                }
                for row in rows {
                    display.write(&mut out, &row)?;
                }
            } else {
                query.poll(|row| display.write(&mut out, &row))?;
            }
            out.flush()?;
            Ok::<_, io::Error>(query)
        })
        .await?;
        query = match result {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            result => result?,
        };
        if !args.follow {
            return Ok(());
        }
        first = false;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[derive(Clone, Copy)]
struct Display {
    verbose: bool,
    json: bool,
    color: bool,
}

fn local_time(timestamp: &str) -> String {
    let Ok(date) = OffsetDateTime::parse(timestamp, &Rfc3339) else {
        return "--:--:--".into();
    };
    let offset = UtcOffset::local_offset_at(date).unwrap_or(UtcOffset::UTC);
    let (hour, minute, second) = date.to_offset(offset).to_hms();
    format!("{hour:02}:{minute:02}:{second:02}")
}

fn short(value: &str, width: usize) -> String {
    let value = terminal(value);
    if value.chars().count() <= width {
        value
    } else {
        let mut label: String = value.chars().take(width - 1).collect();
        label.push('…');
        label
    }
}

fn model(row: &LogEntry) -> String {
    match (row.requested_model.as_deref(), row.actual_model.as_deref()) {
        (Some(a), Some(b)) if a != b => {
            let left = match a.strip_prefix("claude-").and_then(|s| s.split('-').next()) {
                Some(family @ ("opus" | "sonnet" | "haiku" | "fable")) => family,
                _ => a,
            };
            let left = short(left, 15);
            format!("{left} → {}", short(b, 30 - left.chars().count()))
        }
        (Some(id), _) | (_, Some(id)) => short(id, 33),
        _ => "-".into(),
    }
}

fn duration(ms: Option<u64>) -> String {
    match ms {
        Some(ms) if ms < 1000 => format!("{ms}ms"),
        Some(ms) => format!("{:.1}s", ms as f64 / 1000.0),
        None => "-".into(),
    }
}

fn label(value: &Option<String>) -> String {
    terminal(value.as_deref().unwrap_or("-"))
}

fn number(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_owned(), |n| n.to_string())
}

impl Display {
    fn write(&self, out: &mut impl Write, row: &LogEntry) -> io::Result<()> {
        if self.json {
            serde_json::to_writer(&mut *out, row).map_err(|e| {
                io::Error::new(e.io_error_kind().unwrap_or(io::ErrorKind::InvalidData), e)
            })?;
            return writeln!(out);
        }
        let client = match row.client.as_deref() {
            Some("claude_code") => "Claude Code",
            Some("codex_cli") => "Codex CLI",
            _ => "unknown",
        };
        let (color, mut status) = match row.event.as_str() {
            "request_completed" if row.request_purpose.as_deref() == Some("count_tokens") => {
                (32, "COUNT".to_owned())
            }
            "request_completed" => (32, "OK".to_owned()),
            "websocket_warmup" => (36, "WARMUP".to_owned()),
            "request_cancelled" => (33, "CANCELLED".to_owned()),
            "request_incomplete" => (33, "INCOMPLETE".to_owned()),
            _ => {
                let code = row.error.as_ref().map_or("ERROR", |e| &e.code);
                (
                    31,
                    format!("{} {}", number(row.status.map(u64::from)), terminal(code)),
                )
            }
        };
        if let Some(previous) = row.attempts.iter().find(|a| a.outcome == "reselect") {
            status.push_str(" ↻ retry");
            if previous
                .kind
                .as_deref()
                .is_some_and(|kind| kind.starts_with("Quota"))
            {
                status.push_str(" (quota)");
            }
        }
        if self.color {
            status = format!("\x1b[{color}m{status}\x1b[0m");
        }
        let account = row
            .account_name
            .as_deref()
            .or(row.account_id.as_deref())
            .unwrap_or("-");
        writeln!(
            out,
            "{:<8}  {:<11}  {:<10}  {:<33}  {:<16}  {:>8}  {status}",
            local_time(&row.timestamp),
            client,
            short(row.provider.as_deref().unwrap_or("-"), 10),
            model(row),
            short(account, 16),
            duration(row.elapsed_ms)
        )?;
        if self.verbose {
            writeln!(
                out,
                "  {}  id={}  version={}  route={}  purpose={}  transport={}",
                terminal(&row.timestamp),
                terminal(&row.request_id),
                label(&row.client_version),
                label(&row.route),
                label(&row.request_purpose),
                label(&row.transport)
            )?;
            writeln!(
                out,
                "  requested={}  actual={}  effort={}  account_id={}  first={}",
                label(&row.requested_model),
                label(&row.actual_model),
                label(&row.reasoning_effort),
                label(&row.account_id),
                duration(row.first_semantic_ms)
            )?;
            writeln!(
                out,
                "  tokens  in={}  out={}  cached={}  reasoning={}",
                number(row.input_tokens),
                number(row.output_tokens),
                number(row.cached_tokens),
                number(row.reasoning_tokens)
            )?;
            if let Some(error) = &row.error {
                writeln!(
                    out,
                    "  stage={}  committed={}  field={}  upstream={}",
                    label(&row.stage),
                    row.committed.map_or_else(|| "-".into(), |v| v.to_string()),
                    label(&error.field),
                    number(row.upstream_status.map(u64::from))
                )?;
                if let Some(code) = row.websocket_close_code {
                    writeln!(out, "  websocket_close_code={code}")?;
                }
            }
            for a in &row.attempts {
                writeln!(
                    out,
                    "  #{} {} [{}]  {}  {}  {}  sends={}  upstream={}  code={}",
                    number(a.selection),
                    label(&a.account_name),
                    terminal(&a.account_id),
                    terminal(&a.outcome),
                    label(&a.kind),
                    duration(a.elapsed_ms),
                    number(a.attempt_dispatches),
                    number(a.upstream_status.map(u64::from)),
                    label(&a.error_code)
                )?;
            }
        }
        Ok(())
    }
}
