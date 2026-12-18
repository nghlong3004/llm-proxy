//! Exercise the production JSONL formatter through the actual HTTP handlers.
use axum::{body::Body, http::Request};
use llm_proxy::{
    adapters::inbound::http::router, adapters::outbound::accounts::Store, bootstrap,
    config::Config, logging, ports::llm_provider::ProviderRegistry,
};
use serde_json::{Value, json};
use tower::ServiceExt;

#[tokio::test]
async fn validation_reports_schema_paths_once_without_echoing_request_values() {
    let dir = tempfile::tempdir().unwrap();
    let guard = logging::initialize(dir.path(), "debug").unwrap();
    let store = Store::open(dir.path()).unwrap();
    let app = router(bootstrap::http_state(
        store,
        Config::default(),
        ProviderRegistry::default(),
    ));
    let mut messages = vec![json!({"role":"user","content":"SECRET_PROMPT"}); 12];
    messages.push(json!({
        "role": "user",
        "content": [
            {"type":"text","text":"SECRET_TEXT"},
            {"type":"thinking","signature":"SECRET_REASONING"},
            {"type":"tool_reference","tool_name":"SECRET_NAME"}
        ]
    }));
    let cases = [
        (
            "/v1/messages",
            "claude-cli/2.1.351 (external, cli) SECRET_UA",
            json!({"model":"claude-opus-5-5","messages":messages}),
        ),
        (
            "/v1/messages/count_tokens",
            "claude-cli/SECRET_VERSION",
            json!({"model":"claude-opus-SECRET_MODEL","messages":[{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"SECRET_ID","content":[{"type":"SECRET_TYPE"}]}
            ]}]}),
        ),
        (
            "/v1/responses",
            "codex_exec/0.179.0",
            json!({"model":"gpt-6.2-sol","input":[{"type":"SECRET_TYPE"}],"stream":"SECRET_VALUE"}),
        ),
        (
            "/v1/responses",
            "SECRET_CLIENT",
            json!({"model":"gpt-6.2-sol","SECRET_FIELD":"SECRET_VALUE"}),
        ),
    ];
    let mut ids = vec![];
    for (path, agent, body) in cases {
        let request = Request::post(path)
            .header("content-type", "application/json")
            .header("authorization", "Bearer SECRET_AUTH")
            .header("user-agent", agent)
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 400);
        ids.push(
            response.headers()["x-request-id"]
                .to_str()
                .unwrap()
                .to_owned(),
        );
    }
    drop(guard);
    let text = std::fs::read_to_string(dir.path().join("logs/proxy.jsonl")).unwrap();
    assert!(!text.contains("SECRET"));
    // A syntactically valid direct ID is not trusted diagnostic metadata.
    assert!(!text.contains("gpt-6.2-sol"));
    let records: Vec<Value> = text
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records.len(), ids.len());
    for (record, id) in records.iter().zip(ids) {
        assert_eq!(record["request_id"], id);
        assert_eq!(record["level"], "WARN");
        assert_eq!(record["event"], "request_validation_failed");
        assert_eq!(record["stage"], "request_translation");
        assert_eq!(record["status"], 400);
        assert!(record["elapsed_ms"].is_u64());
        assert_eq!(record["committed"], false);
    }
    let first = &records[0];
    assert_eq!(first["client"], "claude_code");
    assert_eq!(first["client_version"], "2.1.351");
    assert_eq!(first["route"], "anthropic_messages");
    assert_eq!(first["model"], "claude-opus-5-5");
    assert_eq!(first["error"]["code"], "unsupported_content_type");
    assert_eq!(
        first["error"]["message"],
        "Unsupported Anthropic content block type"
    );
    assert_eq!(first["error"]["field"], "messages[12].content[2].type");
    assert_eq!(first["error"]["received"], "tool_reference");
    assert_eq!(
        first["error"]["supported"],
        json!([
            "text",
            "image",
            "tool_use",
            "tool_result",
            "thinking",
            "redacted_thinking",
            "server_tool_use",
            "web_search_tool_result"
        ])
    );
    assert_eq!(records[1]["route"], "anthropic_count_tokens");
    assert_eq!(
        records[1]["error"]["field"],
        "messages[0].content[0].content[0].type"
    );
    assert_eq!(records[1]["error"]["received"], "unknown");
    assert!(records[1].get("client_version").is_none());
    assert_eq!(records[2]["client"], "codex_cli");
    assert_eq!(records[2]["client_version"], "0.179.0");
    assert_eq!(records[2]["error"]["field"], "stream");
    assert_eq!(records[3]["error"]["field"], "input");
}
