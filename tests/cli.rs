use std::process::Command;

const EXAMPLE_CONFIG: &str =
    include_str!("../docs/config/.local/state/llm-proxy/config.toml.example");

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn resource_commands_and_flags_match_documented_convention() {
    for (args, expected) in [
        (vec!["use", "--help"], vec!["--classifier", "<PROVIDER>"]),
        (vec!["--help"], vec!["accounts", "serve", "--state-dir"]),
        (
            vec!["accounts", "--help"],
            vec!["add", "status", "reset-quota", "remove", "rename", "use"],
        ),
        (
            vec!["accounts", "status", "--help"],
            vec!["[PROVIDER]", "--refresh", "--output-format", "json"],
        ),
        (
            vec!["accounts", "add", "--help"],
            vec!["<PROVIDER>", "--name", "--login-method", "device-code"],
        ),
        (
            vec!["accounts", "reset-quota", "--help"],
            vec!["<PROVIDER>", "<ACCOUNT_ID>", "--yes", "--retry"],
        ),
        (
            vec!["accounts", "login", "--help"],
            vec!["--name", "--login-method", "device-code"],
        ),
        (
            vec!["accounts", "list", "--help"],
            vec!["--output-format", "json"],
        ),
        (
            vec!["serve", "--help"],
            vec!["--listen-port", "--listen-address"],
        ),
    ] {
        let output = cli(&args);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        for flag in expected {
            assert!(text.contains(flag), "missing {flag}: {text}");
        }
    }
}

#[test]
fn provider_switch_works_and_legacy_mappings_still_fail_before_serving() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().to_str().unwrap();
    let selected = cli(&["--state-dir", root, "use", "codex"]);
    assert!(selected.status.success());
    assert_eq!(
        std::fs::read_to_string(state.path().join("active-provider")).unwrap(),
        "codex"
    );
    assert!(
        !cli(&["--state-dir", root, "use", "unknown"])
            .status
            .success()
    );
    assert_eq!(
        std::fs::read_to_string(state.path().join("active-provider")).unwrap(),
        "codex"
    );
    for group in ["claude_code", "codex"] {
        let config = format!("[model_mappings.{group}]\nsonnet = {{ codex = 'gpt-5.5' }}");
        std::fs::write(state.path().join("config.toml"), config).unwrap();
        let output = cli(&["--state-dir", root, "serve", "--listen-port", "0"]);
        assert!(!output.status.success());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(
            message.contains("model_mappings") && message.contains("[providers.codex.models]"),
            "{message}"
        );
    }
}

#[test]
fn removed_compaction_table_has_actionable_startup_error() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().to_str().unwrap();
    std::fs::write(
        state.path().join("config.toml"),
        "[tool_result_compaction]\nenabled = true",
    )
    .unwrap();
    let output = cli(&["--state-dir", root, "serve", "--listen-port", "0"]);
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("remove [tool_result_compaction]"),
        "{message}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn serve_loads_aliases_and_locks_state_without_a_control_socket() {
    use std::{
        os::unix::fs::PermissionsExt,
        process::{Child, Stdio},
        time::Duration,
    };

    struct RunningProxy(Child);
    impl Drop for RunningProxy {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let state = tempfile::tempdir().unwrap();
    let root = state.path().to_str().unwrap();
    let config = EXAMPLE_CONFIG;
    let config_path = state.path().join("config.toml");
    std::fs::write(&config_path, config).unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let mut proxy = RunningProxy(
        Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
            .args([
                "--state-dir",
                root,
                "serve",
                "--listen-port",
                &port.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let root_url = format!("http://127.0.0.1:{port}");
    let health = format!("{root_url}/health");
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.get(&health).send().await.is_err() {
            assert!(proxy.0.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();

    assert!(!state.path().join("proxy.sock").exists());
    let lock = state.path().join("proxy.lock");
    assert_eq!(
        std::fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let file = std::fs::File::open(lock).unwrap();
    assert!(matches!(
        file.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    let status: serde_json::Value = client
        .get(&health)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["provider"], "codex");
    assert_eq!(status["ready"], false);
    assert!(proxy.0.try_wait().unwrap().is_none());
    assert_eq!(std::fs::read_to_string(config_path).unwrap(), config);

    let response = client
        .post(format!("{root_url}/v1/messages"))
        .json(&serde_json::json!({
            "model":"sonnet", "messages":[{"role":"user", "content":"test"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("accounts add codex")
    );

    assert!(
        Command::new("kill")
            .args(["-INT", &proxy.0.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = proxy.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    file.try_lock().unwrap();
}

#[test]
fn invalid_listen_addresses_are_rejected_before_opening_state() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("unused-state");
    let output = cli(&[
        "--state-dir",
        state.to_str().unwrap(),
        "serve",
        "--listen-address",
        "not-an-ip",
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--listen-address"));
    assert!(!state.exists());
}

#[test]
fn listing_empty_private_state_needs_no_model_or_credentials_and_creates_no_logs() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "list",
        "--output-format",
        "json",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["accounts"], serde_json::json!([]));
    assert!(!dir.path().join("logs").exists());
    assert!(!dir.path().join("reasoning.key").exists());
}

const CODEX_ID: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_ID: &str = "22222222-2222-4222-8222-222222222222";
const GENERATION: &str = "33333333-3333-4333-8333-333333333333";

fn synthetic_registry(state: &std::path::Path) -> serde_json::Value {
    let accounts = [("codex", CODEX_ID), ("future-provider", OTHER_ID)]
        .into_iter()
        .map(|(provider, id)| {
            serde_json::json!({
                "provider": provider,
                "id": id,
                "name": format!("{provider}\u{1b}[2J\nlabel"),
                "subject": "synthetic-user-private",
                "workspace": "synthetic-workspace-private",
                "generation": GENERATION,
                "status": {"kind": "available"},
                "usage": {
                    "credits": {"balance": "0", "unlimited": false},
                    "legacy-marker": 17,
                    "unrecognized-private-field": "not-public"
                },
                "usage_observation": {"source": "inference", "observed_at": 1},
                "status_revision": 7
            })
        })
        .collect::<Vec<_>>();
    let registry = serde_json::json!({
        "version": 1,
        "accounts": accounts,
        "active": {"codex": CODEX_ID, "future-provider": OTHER_ID},
        "operation_sequence": 3,
        "identity_operations": {"synthetic-identity": 3}
    });
    std::fs::write(
        state.join("accounts.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();
    registry
}

#[test]
fn new_login_requires_provider_and_rejects_unsupported_provider_before_opening_state() {
    for args in [
        vec!["accounts", "add", "--name", "test"],
        vec!["accounts", "add", "not-a-provider", "--name", "test"],
        vec!["login", "--name", "test"],
        vec!["login", "not-a-provider", "--name", "test"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("unused-state");
        let output = Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
            .arg("--state-dir")
            .arg(&state)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!state.exists());
    }
}

#[test]
fn invalid_reset_account_id_is_rejected_before_opening_state() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("unused-state");
    let output = cli(&[
        "--state-dir",
        state.to_str().unwrap(),
        "accounts",
        "reset-quota",
        "codex",
        "../../invalid",
        "--yes",
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid account ID"));
    assert!(!state.exists());
}

#[test]
fn status_known_empty_provider_has_no_fake_rows_and_ignores_invalid_model_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), "not = [valid TOML").unwrap();
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "status",
        "codex",
        "--output-format",
        "json",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"accounts": [], "has_errors": false})
    );
    assert!(!dir.path().join("logs").exists());
    assert!(!dir.path().join("reasoning.key").exists());
}

#[test]
fn status_default_is_offline_with_missing_or_unreadable_synthetic_credentials() {
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    std::fs::write(dir.path().join("config.toml"), "invalid = [configuration").unwrap();
    // A directory at one credential filename is unreadable as JSON; the other is absent.
    std::fs::create_dir_all(
        dir.path()
            .join("credentials")
            .join(format!("{CODEX_ID}-{GENERATION}.json")),
    )
    .unwrap();
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "status",
        "--output-format",
        "json",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let accounts = value["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().all(|account| account["active"] == true));
    let text = String::from_utf8(output.stdout).unwrap();
    for private in [
        "synthetic-user-private",
        "synthetic-workspace-private",
        GENERATION,
        "identity_operations",
        "operation_sequence",
        "unrecognized-private-field",
        "not-public",
        "usage_observation",
        "status_revision",
    ] {
        assert!(!text.contains(private), "leaked {private}: {text}");
    }
    assert!(!text.contains('\u{1b}'));
    assert!(!dir.path().join("logs").exists());
    assert!(!dir.path().join("reasoning.key").exists());
}

#[test]
fn status_prints_its_public_report_before_returning_nonzero_on_cached_decode_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = synthetic_registry(dir.path());
    registry["accounts"][0]["usage"] = serde_json::json!({"invalid-cache": true});
    std::fs::write(
        dir.path().join("accounts.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "status",
        "--output-format",
        "json",
    ]);
    assert!(!output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["has_errors"], true);
    assert_eq!(value["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(value["accounts"][0]["refresh_error"], "protocol");
    assert_eq!(value["accounts"][1]["provider"], "future-provider");
    assert!(!dir.path().join("logs").exists());
    assert!(!dir.path().join("reasoning.key").exists());
}

#[test]
fn status_provider_filter_is_exact_and_can_select_existing_future_provider() {
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    for provider in ["codex", "future-provider"] {
        let output = cli(&[
            "--state-dir",
            dir.path().to_str().unwrap(),
            "accounts",
            "status",
            provider,
            "--output-format",
            "json",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(value["accounts"][0]["provider"], provider);
    }
    for provider in ["CODEX", "unknown-provider"] {
        let output = cli(&[
            "--state-dir",
            dir.path().to_str().unwrap(),
            "accounts",
            "status",
            provider,
        ]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Provider không hợp lệ"));
    }
}

#[test]
fn status_table_labels_actual_accounts_and_sanitizes_terminal_sequences() {
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    for command in [&["status"][..], &["accounts", "status"][..]] {
        let mut args = vec!["--state-dir", dir.path().to_str().unwrap()];
        args.extend_from_slice(command);
        let output = cli(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.starts_with("CODEX\n  * "));
        assert!(text.contains("\nFUTURE-PROVIDER\n  * "));
        assert_eq!(text.matches("\n  * ").count(), 2);
        assert!(text.contains("[Sẵn sàng]"));
        assert!(text.contains("Cache từ"));
        assert!(text.contains("(từ inference)"));
        assert!(!text.contains('\u{1b}'));
        assert!(!text.contains("\nlabel"));
        assert!(!text.contains("Đã dùng 0%"));
    }
}

#[test]
fn legacy_list_json_retains_old_envelope_and_raw_usage_without_new_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mut expected = synthetic_registry(dir.path());
    for account in expected["accounts"].as_array_mut().unwrap() {
        account.as_object_mut().unwrap().remove("usage_observation");
        account.as_object_mut().unwrap().remove("status_revision");
    }
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "list",
        "--output-format",
        "json",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value, expected);
}

#[test]
fn legacy_remove_still_removes_the_requested_synthetic_account() {
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "remove",
        CODEX_ID,
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "list",
        "--output-format",
        "json",
    ]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(value["accounts"][0]["id"], OTHER_ID);
}

#[test]
fn account_shortcuts_remain_compatible_but_main_help_shows_only_canonical_groups() {
    let help = String::from_utf8(cli(&["--help"]).stdout).unwrap();
    assert!(
        !help
            .lines()
            .any(|line| line.trim_start().starts_with("status "))
    );
    assert!(!help.contains("reset-quota"));
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    let state = dir.path().to_str().unwrap();
    let canonical = cli(&[
        "--state-dir",
        state,
        "accounts",
        "status",
        "codex",
        "--output-format",
        "json",
    ]);
    let legacy = cli(&[
        "--state-dir",
        state,
        "status",
        "codex",
        "--output-format",
        "json",
    ]);
    assert!(canonical.status.success());
    assert!(legacy.status.success());
    assert_eq!(canonical.stdout, legacy.stdout);
    for args in [
        vec!["login", "--help"],
        vec!["reset-quota", "--help"],
        vec!["accounts", "status", "--refresh", "--help"],
    ] {
        assert!(cli(&args).status.success());
    }
}

#[test]
fn account_status_refresh_routes_to_existing_workflow_without_touching_unsupported_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let expected = synthetic_registry(dir.path());
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "status",
        "future-provider",
        "--refresh",
        "--output-format",
        "json",
    ]);
    assert!(!output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["accounts"][0]["refresh_error"], "unsupported");
    assert_eq!(report["accounts"].as_array().unwrap().len(), 1);
    let actual: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("accounts.json")).unwrap()).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn remove_accepts_unique_eight_character_prefix() {
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    let output = cli(&[
        "--state-dir",
        dir.path().to_str().unwrap(),
        "accounts",
        "remove",
        &CODEX_ID[..8],
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("accounts.json")).unwrap()).unwrap();
    assert_eq!(registry["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(registry["accounts"][0]["id"], OTHER_ID);
    assert!(registry["active"].get("codex").is_none());
}

#[test]
fn accounts_can_be_renamed_selected_and_removed_by_name() {
    use llm_proxy::{adapters::outbound::accounts::Store, domain::account::Credential};

    let dir = tempfile::tempdir().unwrap();
    let server_store = Store::open(dir.path()).unwrap();
    let root = dir.path().to_str().unwrap();
    let credential = |subject: &str| Credential {
        subject: subject.into(),
        account_id: "synthetic-workspace".into(),
        access_token: "synthetic-access".into(),
        refresh_token: "synthetic-refresh".into(),
        id_token: None,
        expires_at: u64::MAX,
        generation: String::new(),
    };
    let personal = server_store
        .login("personal", credential("personal"))
        .unwrap();
    let work = server_store.login("work", credential("work")).unwrap();
    let other = server_store
        .login_for("other", "other", credential("other"))
        .unwrap();

    let accounts = |args: &[&str]| {
        let mut command = vec!["--state-dir", root, "accounts"];
        command.extend_from_slice(args);
        cli(&command)
    };
    let duplicate = accounts(&["rename", "work", &other.name]);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already in use"));

    for args in [
        &["rename", "work", "work new"][..],
        &["use", "work new"][..],
    ] {
        let output = accounts(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(!accounts(&["use", "work"]).status.success());
    let saved = Store::open(dir.path()).unwrap().list().unwrap();
    assert_eq!(saved.active["codex"], work.id);
    assert_eq!(saved.active["other"], other.id);
    let status = accounts(&["status", "codex"]);
    assert!(status.status.success());
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(status.contains("* work new [Sẵn sàng]"));
    assert!(status.contains(&format!("ID {}", work.id)));

    let select = || server_store.select_at(&Default::default(), 100).unwrap();
    let lease = select();
    assert_eq!(lease.account.identity(), work.identity());
    assert_eq!(lease.account.name, "work new");
    assert!(accounts(&["remove", "work new"]).status.success());
    assert_eq!(select().account.id, personal.id);
    assert_eq!(lease.credential.access_token, "synthetic-access");
    assert!(server_store.lease(&work.id).is_err());
}

#[test]
fn legacy_duplicate_names_and_id_collisions_require_disambiguation() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = synthetic_registry(dir.path());
    let path = dir.path().join("accounts.json");
    registry["accounts"][0]["name"] = serde_json::json!("work");
    registry["accounts"][1]["name"] = serde_json::json!("work");
    let before = serde_json::to_vec(&registry).unwrap();
    std::fs::write(&path, &before).unwrap();
    let root = dir.path().to_str().unwrap();
    let accounts = |args: &[&str]| {
        let mut command = vec!["--state-dir", root, "accounts"];
        command.extend_from_slice(args);
        cli(&command)
    };

    for args in [
        &["rename", "work", "unique"][..],
        &["use", "work"][..],
        &["remove", "work"][..],
    ] {
        let output = accounts(args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("ambiguous"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    assert!(
        accounts(&["rename", "--id", OTHER_ID, CODEX_ID])
            .status
            .success()
    );
    registry["accounts"][1]["name"] = serde_json::json!(CODEX_ID);
    let renamed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(renamed, registry);
    let ambiguous = accounts(&["remove", CODEX_ID]);
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("ambiguous"));
    assert!(accounts(&["remove", "--name", CODEX_ID]).status.success());
    assert!(accounts(&["use", "work"]).status.success());
    let remaining: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(remaining["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["accounts"][0]["id"], CODEX_ID);
}

#[test]
fn remove_rejects_ambiguous_prefix_across_providers_until_extended() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = synthetic_registry(dir.path());
    let collision = "11111111-2222-4222-8222-222222222222";
    registry["accounts"][1]["id"] = serde_json::json!(collision);
    registry["active"]["future-provider"] = serde_json::json!(collision);
    let path = dir.path().join("accounts.json");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    let before = std::fs::read(&path).unwrap();
    let state = dir.path().to_str().unwrap();
    let ambiguous = cli(&["--state-dir", state, "accounts", "remove", "11111111"]);
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("ambiguous"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let precise = cli(&["--state-dir", state, "accounts", "remove", "11111111-1111"]);
    assert!(precise.status.success());
    let remaining: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(remaining["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["accounts"][0]["id"], collision);
}

#[test]
fn remove_rejects_short_invalid_or_unknown_prefix_without_changing_registry() {
    let dir = tempfile::tempdir().unwrap();
    synthetic_registry(dir.path());
    let path = dir.path().join("accounts.json");
    let before = std::fs::read(&path).unwrap();
    for prefix in ["1111111", "ffffffff", "../credentials", "not-an-id"] {
        let output = cli(&[
            "--state-dir",
            dir.path().to_str().unwrap(),
            "accounts",
            "remove",
            prefix,
        ]);
        assert!(!output.status.success());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn reset_quota_still_requires_full_uuid_not_removal_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("unused-state");
    for args in [
        vec!["accounts", "reset-quota", "codex", &CODEX_ID[..8], "--yes"],
        vec!["reset-quota", "codex", &CODEX_ID[..8], "--yes"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
            .arg("--state-dir")
            .arg(&state)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid account ID"));
        assert!(!state.exists());
    }
}

#[test]
fn example_config_and_codex_endpoint_remain_valid_after_rust_module_renames() {
    let config: llm_proxy::config::Config = toml::from_str(EXAMPLE_CONFIG).unwrap();
    config.validate().unwrap();
    assert_eq!(config.default_provider, "codex");
    assert_eq!(
        config.providers.codex.endpoint,
        "https://chatgpt.com/backend-api/codex/responses"
    );
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn use_switches_both_clients_on_one_running_server() {
    use axum::{Json, Router, routing::post};
    use serde_json::{Value, json};
    use std::{process::Stdio, time::Duration};

    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = upstream.local_addr().unwrap();
    let mock = Router::new().route(
        "/api/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            if body["messages"][0]["role"] == "system" {
                assert_eq!(body["model"], "example-classifier");
                return Err(axum::http::StatusCode::FORBIDDEN);
            }
            assert_eq!(body["model"], "example-large");
            Ok(Json(
                json!({"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}),
            ))
        }),
    );
    let task = tokio::spawn(async move { axum::serve(upstream, mock).await.unwrap() });
    let state = tempfile::tempdir().unwrap();
    let root = state.path().to_str().unwrap();
    let config = include_str!("../docs/config/openai-compatible.toml.example")
        .replace("https://gateway.example.com", &format!("http://{addr}"))
        + "\nclassifier='example-classifier'\n[providers.example.options]\nreasoning_effort=true\neffort_map.example-large={medium='high'}\n";
    assert!(!config.contains("https://"));
    let path = state.path().join("config.toml");
    std::fs::write(&path, &config).unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = socket.local_addr().unwrap();
    drop(socket);
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    assert!(cli(&["--state-dir", root, "use", "codex"]).status.success());
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
            .args([
                "--state-dir",
                root,
                "serve",
                "--listen-port",
                &listen.port().to_string(),
            ])
            .env("UPSTREAM_API_KEY", "mock-value")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let health = format!("http://{listen}/health");
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.get(&health).send().await.is_err() {
            assert!(server.0.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    for (switch, expected) in [
        (None, "codex"),
        (Some("example"), "example"),
        (Some("codex"), "codex"),
    ] {
        if let Some(name) = switch {
            assert!(cli(&["--state-dir", root, "use", name]).status.success());
        }
        let status: Value = client
            .get(&health)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["provider"], expected);
        for (endpoint, body) in [
            (
                "messages",
                json!({"model":"sonnet","messages":[{"role":"user","content":"hello"}],
                    "output_config":{"effort":"medium"}}),
            ),
            ("responses", json!({"model":"agent","input":"hello"})),
        ] {
            let response = client
                .post(format!("http://{listen}/v1/{endpoint}"))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status().as_u16(),
                if expected == "codex" { 503 } else { 200 }
            );
        }
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), config);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let output = cli(&[
                "--state-dir",
                root,
                "logs",
                "--provider",
                "example",
                "--json",
            ]);
            assert!(output.status.success());
            let rows: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
                .into_iter()
                .map(Result::unwrap)
                .collect();
            if rows.len() == 2 {
                assert_eq!(rows[0]["reasoning_effort"], "high");
                assert!(rows[1]["reasoning_effort"].is_null());
                for row in rows {
                    assert_eq!(row["actual_model"], "example-large");
                    assert_eq!(row["endpoint"], "chat_completions");
                    assert!(row["account_id"].is_null());
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    // An empty Codex registry yields 503. The mock classifier deliberately
    // rejects with 403 so no test ever fabricates a permission verdict.
    let review = || {
        client
            .post(format!("http://{listen}/v1/messages"))
            .json(&json!({
                "model":"sonnet",
                "system":"You are a security monitor for autonomous AI coding agents.",
                "messages":[{"role":"user","content":"synthetic review"}]
            }))
    };
    assert!(
        cli(&["--state-dir", root, "use", "example"])
            .status
            .success()
    );
    assert_eq!(review().send().await.unwrap().status(), 503);
    let select = |name| {
        cli(&["--state-dir", root, "use", "--classifier", name])
            .status
            .success()
    };
    assert!(select("example"));
    assert_eq!(review().send().await.unwrap().status(), 403);
    assert!(cli(&["--state-dir", root, "use", "codex"]).status.success());
    assert!(!select("unknown"));
    assert_eq!(review().send().await.unwrap().status(), 403);
    let saved = state.path().join("active-classifier");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "example");
    std::fs::write(&saved, "removed").unwrap();
    assert!(review().send().await.unwrap().status().is_server_error());
    assert!(select("codex"));
    assert_eq!(review().send().await.unwrap().status(), 503);
    assert_eq!(
        std::fs::read_to_string(state.path().join("active-provider")).unwrap(),
        "codex"
    );
    assert_eq!(
        std::fs::read_to_string(state.path().join("config.toml")).unwrap(),
        config
    );
    task.abort();
}
