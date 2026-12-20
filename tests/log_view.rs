//! Read-only queries against synthetic storage, without a provider or live account.
use llm_proxy::{bootstrap, domain::log::LogFilter};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::Command,
};
use tempfile::TempDir;

fn directory() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("logs")).unwrap();
    dir
}

fn append(path: &Path, value: Value) {
    let mut out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(out, "{value}").unwrap();
}

fn completed(id: &str) -> Value {
    json!({
        "timestamp": "2026-01-02T03:04:05.123456Z", "level": "INFO",
        "fields": {
            "event": "request_completed", "request_id": id, "client": "claude_code",
            "model": "claude-sonnet-4-6", "elapsed_ms": 1850, "output_tokens": 12,
            "route": "anthropic_messages", "prompt": "SECRET", "credential":"SECRET"
        }
    })
}

fn run(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
        .env("TZ", "UTC")
        .arg("--state-dir")
        .arg(root)
        .arg("logs")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("SECRET") && !text.contains('\x1b'));
    text
}

#[test]
fn old_and_new_records_join_across_rotation_and_filter_before_tail() {
    let dir = directory();
    let archive = dir.path().join("logs/proxy.1.jsonl");
    let current = dir.path().join("logs/proxy.jsonl");
    fs::write(
        dir.path().join("accounts.json"),
        json!({
            "accounts":[{"id":"a","name":"first"},{"id":"b","name":"second","subject":"SECRET"}]
        })
        .to_string(),
    )
    .unwrap();
    append(
        &archive,
        json!({"fields":{
            "event":"upstream_attempt","provider":"codex","request_id":"r1",
            "account_id":"a","transport":"http","actual_model":"gpt-5.5","request_purpose":"conversation"
        }}),
    );
    append(
        &archive,
        json!({"fields":{
            "event":"provider_attempt_finished","provider":"codex","account_id":"a",
            "request_id":"r1","outcome":"reselect","kind":"Quota","selection":1
        }}),
    );
    append(&archive, completed("other"));
    append(
        &current,
        json!({"fields":{
            "event":"upstream_attempt","provider":"codex","account_id":"b","request_id":"r1",
            "actual_model":"gpt-5.5","reasoning_effort":"high","transport":"http"
        }}),
    );
    append(
        &current,
        json!({"fields":{
            "event":"provider_attempt_finished","provider":"codex","account_id":"b",
            "request_id":"r1","outcome":"completed","selection":2
        }}),
    );
    append(&current, completed("r1"));
    append(&current, completed("newer"));

    let output = run(
        dir.path(),
        &[
            "--json",
            "--tail",
            "1",
            "--client",
            "claude",
            "--model",
            "gpt-5.5",
            "--provider",
            "codex",
            "--account",
            "first",
        ],
    );
    let row: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(row["request_id"], "r1");
    assert_eq!(row["requested_model"], "claude-sonnet-4-6");
    assert_eq!(row["actual_model"], "gpt-5.5");
    assert_eq!(row["account_name"], "second");
    assert_eq!(row["attempts"][0]["account_name"], "first");
    assert_eq!(row["attempts"][1]["outcome"], "completed");
    let table = run(dir.path(), &["--request-id", "r1", "--verbose"]);
    for label in [
        "03:04:05",
        "Claude Code",
        "sonnet → gpt-5.5",
        "second",
        "retry",
        "first",
        "effort=high",
        "out=12",
        "1.9s",
    ] {
        assert!(table.contains(label), "missing {label}: {table}");
    }
    assert_eq!(
        run(dir.path(), &["--json", "--account", "b"])
            .lines()
            .count(),
        1
    );
    assert_eq!(
        run(dir.path(), &["--json", "--model", "claude-sonnet-4-6"])
            .lines()
            .count(),
        3
    );
    assert!(run(dir.path(), &["--json", "--client", "codex"]).is_empty());
}

#[test]
fn flat_errors_only_expose_known_fields_and_terminal_escapes_are_removed() {
    let dir = directory();
    let path = dir.path().join("logs/proxy.jsonl");
    append(
        &path,
        json!({
            "timestamp":"2026-01-02T03:04:05Z","level":"WARN","request_id":"bad",
            "client":"codex_cli","event":"request_failed","model":"gpt-5.5",
            "status":429,"error":{"code":"rate_limit","field":"tools\u{1b}[0m","message":"SECRET"},
            "reasoning":"SECRET","token":"SECRET","tool":"SECRET"
        }),
    );
    append(&path, completed("new"));
    let text = run(dir.path(), &["--errors", "-v"]);
    assert!(text.contains("429 rate_limit") && text.contains("Codex CLI"));
    assert!(!text.contains('→') && !text.contains("Claude Code"));
    let output = run(dir.path(), &["--errors", "--json"]);
    let row: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(row["error"]["code"], "rate_limit");
    assert_eq!(row["status"], 429);
    assert!(row["actual_model"].is_null());
}

#[test]
fn cursor_handles_partial_lines_rotation_nul_oversize_and_restart() {
    let dir = directory();
    let path = dir.path().join("logs/proxy.jsonl");
    let mut query =
        bootstrap::log_query(Some(dir.path().to_owned()), LogFilter::default()).unwrap();
    assert!(query.tail(50).unwrap().is_empty());
    let bytes = completed("one").to_string();
    fs::write(
        &path,
        format!("bad\n{}\n\0\0{}", "x".repeat(50000), &bytes[..10]),
    )
    .unwrap();
    assert!(query.tail(50).unwrap().is_empty());
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "{}", &bytes[10..]).unwrap();
    assert_eq!(query.tail(50).unwrap()[0].request_id, "one");
    append(&path, completed("two"));
    fs::rename(&path, dir.path().join("logs/proxy.1.jsonl")).unwrap();
    append(&path, completed("three"));
    let mut ids = vec![];
    query
        .poll(|row| {
            ids.push(row.request_id);
            Ok(())
        })
        .unwrap();
    assert_eq!(ids, ["two", "three"]);
    assert!(query.tail(50).unwrap().is_empty());
    fs::write(&path, "").unwrap();
    assert!(query.tail(50).unwrap().is_empty());
    append(&path, completed("four"));
    assert_eq!(query.tail(50).unwrap()[0].request_id, "four");
}

#[test]
fn logs_accept_relative_time_reject_invalid_flags_and_never_create_state() {
    let dir = directory();
    let absent = dir.path().join("absent");
    assert!(run(&absent, &["--json", "--since", "1h"]).is_empty());
    assert!(!absent.exists());
    let path = dir.path().join("logs/proxy.jsonl");
    let mut old = completed("old");
    old["timestamp"] = json!("2000-01-01T00:00:00Z");
    append(&path, old);
    let mut future = completed("future");
    future["timestamp"] = json!("2099-01-01T00:00:00Z");
    append(&path, future);
    assert_eq!(
        run(dir.path(), &["--json", "--since", "1h"])
            .lines()
            .count(),
        1
    );
    for args in [
        ["--since", "1y"],
        ["--since", "1🎉"],
        ["--tail", "1001"],
        ["--client", "other"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
            .env("LLM_PROXY_STATE_DIR", dir.path())
            .arg("logs")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
}
