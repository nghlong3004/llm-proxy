//! Claude Web wire contracts using disposable state and a synthetic loopback upstream.
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use http_body_util::BodyExt;
use llm_proxy::{
    accounts::{Account, AccountStatus, Store},
    adapters::{
        inbound::http::router,
        outbound::{claude_web::ClaudeWeb, sse::Decoder},
    },
    config::{Config, ModelPolicy},
    ports::llm_provider::ProviderRegistry,
};
use serde_json::{Value, json};
use std::{
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use uuid::Uuid;

const API_ORG: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const CHAT_ORG: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const OTHER_ORG: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const SUBJECT: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_SUBJECT: &str = "22222222-2222-4222-8222-222222222222";
const FILE: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const MODEL: &str = "claude-sonnet-5-5";

#[derive(Clone, Copy)]
enum Reply {
    Status(StatusCode),
    Truncated,
    ToolBlock,
    Stop(&'static str),
}

struct Capture {
    step: &'static str,
    path: String,
    headers: HeaderMap,
    body: Value,
}

#[derive(Default)]
struct Upstream {
    calls: Mutex<Vec<Capture>>,
    reply: Mutex<Option<Reply>>,
    settings_failure: Mutex<Option<StatusCode>>,
}

impl Upstream {
    fn record(&self, step: &'static str, path: &str, headers: HeaderMap, body: Value) {
        self.calls.lock().unwrap().push(Capture {
            step,
            path: path.into(),
            headers,
            body,
        });
    }
}

async fn bootstrap(State(state): State<Arc<Upstream>>, headers: HeaderMap) -> Response {
    let subject = match headers.get("cookie").and_then(|value| value.to_str().ok()) {
        Some("sessionKey=synthetic-one" | "sessionKey=synthetic-renewed") => Some(SUBJECT),
        Some("sessionKey=synthetic-two") => Some(OTHER_SUBJECT),
        _ => None,
    };
    state.record("bootstrap", "/api/bootstrap", headers, Value::Null);
    if let Some(subject) = subject {
        Json(json!({"account": {"uuid": subject}})).into_response()
    } else {
        (StatusCode::UNAUTHORIZED, "synthetic secret upstream body").into_response()
    }
}

async fn organizations(State(state): State<Arc<Upstream>>, headers: HeaderMap) -> Json<Value> {
    state.record("organizations", "/api/organizations", headers, Value::Null);
    Json(json!([
        {"id": 10, "uuid": API_ORG, "capabilities": ["api"]},
        {"id": 20, "uuid": OTHER_ORG, "capabilities": ["chat"]},
        {"id": 30, "uuid": CHAT_ORG, "capabilities": ["chat", "claude_max"]}
    ]))
}

async fn create(
    State(state): State<Arc<Upstream>>,
    Path(org): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> StatusCode {
    state.record(
        "create",
        &format!("/api/organizations/{org}/chat_conversations"),
        headers,
        body,
    );
    StatusCode::CREATED
}

async fn settings(
    State(state): State<Arc<Upstream>>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> StatusCode {
    state.record(
        "settings",
        &format!("/api/organizations/{org}/chat_conversations/{id}"),
        headers,
        body,
    );
    state
        .settings_failure
        .lock()
        .unwrap()
        .take()
        .unwrap_or(StatusCode::NO_CONTENT)
}

async fn upload(
    State(state): State<Arc<Upstream>>,
    Path(org): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Json<Value> {
    let contains = |needle: &[u8]| body.windows(needle.len()).any(|bytes| bytes == needle);
    state.record(
        "upload",
        &format!("/api/{org}/upload"),
        headers,
        json!({
            "part": contains(b"name=\"file\""),
            "filename": contains(b"filename=\"image.png\""),
            "bytes": contains(&[1, 2, 3]),
        }),
    );
    Json(json!({"file_uuid": FILE}))
}

async fn complete(
    State(state): State<Arc<Upstream>>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let raw = body["rendering_mode"] == "raw";
    state.record(
        "completion",
        &format!("/api/organizations/{org}/chat_conversations/{id}/completion"),
        headers,
        body,
    );
    let reply = state.reply.lock().unwrap().take();
    if let Some(Reply::Status(status)) = reply {
        return (
            status,
            [("Retry-After", "30")],
            "synthetic secret upstream body",
        )
            .into_response();
    }
    let frames = if raw {
        if matches!(reply, Some(Reply::Truncated)) {
            "data: {\"completion\":\"Hel\"}".to_owned()
        } else {
            let stop = match reply {
                Some(Reply::Stop(reason)) => reason,
                _ => "stop_sequence",
            };
            sse([
                json!({"completion":"Hel","stop_reason":null}),
                json!({"completion":"lo","stop_reason":stop,
                    "usage":{"input_tokens":12,"output_tokens":5,"cache_read_input_tokens":3}}),
            ])
        }
    } else {
        let mut frames = vec![json!({
            "type":"message_start",
            "message":{"usage":{"input_tokens":12,"cache_read_input_tokens":3}}
        })];
        if matches!(reply, Some(Reply::ToolBlock)) {
            frames.push(
                json!({"type":"content_block_start","index":0,"content_block":{
                    "type":"tool_use","id":"toolu_private","name":"unexpected","input":{}
                }}),
            );
        } else {
            frames.extend([
                json!({"type":"content_block_start","index":2,"content_block":{"type":"thinking"}}),
                json!({"type":"content_block_delta","index":2,"delta":{
                    "type":"thinking_summary_delta","summary":{"text":"Plan"}
                }}),
                json!({"type":"content_block_delta","index":2,"delta":{
                    "type":"signature_delta","signature":"private upstream signature"
                }}),
                json!({"type":"content_block_stop","index":2}),
                json!({"type":"content_block_start","index":4,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":4,"delta":{"type":"text_delta","text":"Hello"}}),
                json!({"type":"content_block_stop","index":4}),
            ]);
            if !matches!(reply, Some(Reply::Truncated)) {
                let stop = match reply {
                    Some(Reply::Stop(reason)) => reason,
                    _ => "max_tokens",
                };
                frames.extend([
                    json!({"type":"message_delta","delta":{"stop_reason":stop},"usage":{"output_tokens":5}}),
                    json!({"type":"message_stop"}),
                ]);
            }
        }
        sse(frames)
    };
    (
        [("content-type", "text/event-stream; charset=utf-8")],
        frames,
    )
        .into_response()
}

fn sse(frames: impl IntoIterator<Item = Value>) -> String {
    frames
        .into_iter()
        .map(|frame| format!("data: {frame}\r\n\r\n"))
        .collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    upstream: Arc<Upstream>,
    store: Store,
    provider: ClaudeWeb,
    proxy: Router,
    origin: String,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let upstream = Arc::new(Upstream::default());
        let app = Router::new()
            .route("/api/bootstrap", get(bootstrap))
            .route("/api/organizations", get(organizations))
            .route("/api/organizations/{org}/chat_conversations", post(create))
            .route(
                "/api/organizations/{org}/chat_conversations/{id}",
                put(settings),
            )
            .route("/api/{org}/upload", post(upload))
            .route(
                "/api/organizations/{org}/chat_conversations/{id}/completion",
                post(complete),
            )
            .with_state(upstream.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let provider = ClaudeWeb::with_endpoint(store.clone(), &format!("{origin}/")).unwrap();
        let mut providers = ProviderRegistry::default();
        providers.register(Arc::new(provider.clone()));
        let mut config = Config {
            default_model: Some("gpt-6.1-sol".into()),
            ..Config::default()
        };
        config.aliases.insert("sonnet".into(), MODEL.into());
        config.models.insert(
            MODEL.into(),
            ModelPolicy {
                provider: Some("claude-web".into()),
                ..Default::default()
            },
        );
        let proxy = router(llm_proxy::bootstrap::http_state(
            store.clone(),
            config,
            providers,
        ));
        Self {
            _dir: dir,
            upstream,
            store,
            provider,
            proxy,
            origin,
            server,
        }
    }

    async fn add(&self, name: &str, cookie: &str, organization: Option<&str>) -> Account {
        let organization = organization.map(|id| id.parse().unwrap());
        llm_proxy::application::account_commands::login_for(
            self.store.clone(),
            "claude-web".into(),
            name.into(),
            async {
                Ok(self
                    .provider
                    .authenticate(cookie.into(), organization)
                    .await?)
            },
        )
        .await
        .unwrap()
    }

    async fn send(&self, value: Value) -> (StatusCode, HeaderMap, String) {
        let request = Request::post("/v1/messages")
            .header("content-type", "application/json")
            .header("authorization", "Bearer incoming-client-only")
            .header("cookie", "sessionKey=incoming-client-only")
            .body(Body::from(value.to_string()))
            .unwrap();
        let response = self.proxy.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    }

    fn take_calls(&self) -> Vec<Capture> {
        std::mem::take(&mut *self.upstream.calls.lock().unwrap())
    }

    fn reply(&self, reply: Reply) {
        *self.upstream.reply.lock().unwrap() = Some(reply);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn text_request(stream: bool) -> Value {
    json!({
        "model": "sonnet",
        "stream": stream,
        "max_tokens": 123,
        "system": "Synthetic system.",
        "messages": [
            {"role": "user", "content": "First turn"},
            {"role": "user", "content": "More context"},
            {"role": "assistant", "content": "First answer"},
            {"role": "user", "content": "Follow-up"}
        ],
        "thinking": {"type":"enabled", "budget_tokens":1024}
    })
}

fn steps(calls: &[Capture]) -> Vec<&'static str> {
    calls.iter().map(|call| call.step).collect()
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn bootstrap_import_pins_user_workspace_and_generation() {
    let fixture = Fixture::new().await;
    let invalid = fixture
        .provider
        .authenticate("sessionKey=synthetic-one; extra=bad".into(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(invalid.status, 400);
    assert!(fixture.take_calls().is_empty());
    let failure = fixture
        .provider
        .authenticate("unrecognized-session".into(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(failure.status, 401);
    assert!(!failure.to_string().contains("synthetic secret"));
    assert_eq!(steps(&fixture.take_calls()), ["bootstrap"]);
    let denied = fixture
        .provider
        .authenticate("synthetic-one".into(), Some(API_ORG.parse().unwrap()))
        .await
        .err()
        .unwrap();
    assert_eq!(denied.status, 403);

    let original = fixture
        .add("primary", "sessionKey=synthetic-one\n", None)
        .await;
    let renewed = fixture.add("primary", "synthetic-renewed", None).await;
    assert_eq!(original.id, renewed.id);
    assert_eq!(renewed.subject, SUBJECT);
    assert_eq!(renewed.workspace, CHAT_ORG);
    assert_ne!(original.generation, renewed.generation);
    let other_workspace = fixture
        .add("workspace", "synthetic-renewed", Some(OTHER_ORG))
        .await;
    let other_user = fixture.add("secondary", "synthetic-two", None).await;
    assert_ne!(renewed.id, other_workspace.id);
    assert_ne!(renewed.id, other_user.id);
    assert_eq!(other_workspace.workspace, OTHER_ORG);
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn temporary_conversation_and_both_sse_modes_follow_clewdr_contract() {
    let fixture = Fixture::new().await;
    fixture.add("primary", "synthetic-one", None).await;
    fixture.take_calls();
    let mut conversation_ids = Vec::new();

    for streaming in [false, true] {
        let (status, _, body) = fixture.send(text_request(streaming)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("private upstream signature"));
        if streaming {
            let mut decoder = Decoder::default();
            let frames = decoder.push(body.as_bytes()).unwrap();
            let start = frames
                .iter()
                .find(|frame| frame["type"] == "message_start")
                .unwrap();
            assert_eq!(start["message"]["model"], "sonnet");
            assert_eq!(start["message"]["usage"]["input_tokens"], 12);
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["delta"]["thinking"] == "Plan")
            );
            assert!(frames.iter().any(|frame| frame["delta"]["text"] == "Hello"));
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["delta"]["stop_reason"] == "max_tokens")
            );
            assert_eq!(frames.last().unwrap()["type"], "message_stop");
        } else {
            let message: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(message["model"], "sonnet");
            assert_eq!(message["content"][0]["text"], "Hello");
            assert_eq!(message["usage"]["input_tokens"], 12);
            assert_eq!(message["usage"]["cache_read_input_tokens"], 3);
            assert_eq!(message["usage"]["output_tokens"], 5);
        }
        let calls = fixture.take_calls();
        assert_eq!(
            steps(&calls),
            [
                "bootstrap",
                "organizations",
                "create",
                "settings",
                "completion"
            ]
        );
        for call in &calls {
            assert_eq!(call.headers["cookie"], "sessionKey=synthetic-one");
            assert_eq!(call.headers["origin"], fixture.origin);
            assert!(!call.headers.contains_key("authorization"));
        }
        let [_, _, create, settings, completion] = calls.as_slice() else {
            unreachable!()
        };
        let id: Uuid = serde_json::from_value(create.body["uuid"].clone()).unwrap();
        conversation_ids.push(id);
        assert_eq!(
            create.path,
            format!("/api/organizations/{CHAT_ORG}/chat_conversations")
        );
        assert_eq!(
            create.body,
            json!({"uuid":id,"name":"","is_temporary":true})
        );
        assert_eq!(
            create.headers["referer"],
            format!("{}/new?incognito", fixture.origin)
        );
        assert_eq!(settings.path, format!("{}/{id}", create.path));
        assert_eq!(settings.body["settings"]["paprika_mode"], "extended");
        assert_eq!(completion.path, format!("{}/completion", settings.path));
        assert_eq!(
            completion.headers["referer"],
            format!("{}/chat/{id}", fixture.origin)
        );
        assert_eq!(completion.headers["accept"], "text/event-stream");
        assert_eq!(completion.body["model"], MODEL);
        assert_eq!(completion.body["max_tokens_to_sample"], 123);
        assert_eq!(
            completion.body["rendering_mode"],
            if streaming { "messages" } else { "raw" }
        );
        assert_eq!(completion.body["prompt"], "");
        assert!(completion.body.get("create_conversation_params").is_none());
        let attachment = &completion.body["attachments"][0];
        let transcript = "Synthetic system.\n\n\x08Human: First turn\nMore context\n\n\x08Assistant: First answer\n\n\x08Human: Follow-up";
        assert_eq!(attachment["extracted_content"], transcript);
        assert_eq!(attachment["file_size"], transcript.len());
        assert_eq!(attachment["file_name"], "paste.txt");
    }
    assert_ne!(conversation_ids[0], conversation_ids[1]);
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn image_upload_uses_selected_workspace_and_free_chats_use_provider_defaults() {
    let fixture = Fixture::new().await;
    fixture
        .add("workspace", "synthetic-one", Some(OTHER_ORG))
        .await;
    fixture.take_calls();
    let mut request = text_request(false);
    request["messages"][3]["content"] = json!([
        {"type":"text","text":"Follow-up"},
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AQID"}}
    ]);
    let (status, _, body) = fixture.send(request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = fixture.take_calls();
    assert_eq!(
        steps(&calls),
        [
            "bootstrap",
            "organizations",
            "create",
            "settings",
            "upload",
            "completion"
        ]
    );
    assert!(calls[2].path.contains(OTHER_ORG));
    assert!(calls[3].body["settings"]["paprika_mode"].is_null());
    let upload = &calls[4];
    assert_eq!(upload.path, format!("/api/{OTHER_ORG}/upload"));
    assert!(
        upload.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    assert_eq!(
        upload.body,
        json!({"part":true,"filename":true,"bytes":true})
    );
    assert_eq!(calls[5].body["files"], json!([FILE]));
    assert!(calls[5].body.get("model").is_none());
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn unsupported_requests_fail_before_upstream_dispatch() {
    let fixture = Fixture::new().await;
    fixture.add("primary", "synthetic-one", None).await;
    fixture.take_calls();
    let mut request = text_request(false);
    request["output_config"] = json!({"format":{"type":"json_schema","schema":{"type":"object"}}});
    assert_eq!(fixture.send(request).await.0, StatusCode::BAD_REQUEST);
    let mut request = text_request(false);
    request["tools"] = json!([{"name":"lookup","input_schema":{"type":"object"}}]);
    assert_eq!(
        fixture.send(request.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    request["tool_choice"] = json!({"type":"tool","name":"lookup"});
    assert_eq!(fixture.send(request).await.0, StatusCode::BAD_REQUEST);
    let mut request = text_request(false);
    request["messages"][3]["content"] = json!([
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":"%%%"}}
    ]);
    assert_eq!(fixture.send(request).await.0, StatusCode::BAD_REQUEST);
    assert!(fixture.take_calls().is_empty());
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn oversized_completion_payload_fails_before_creating_or_uploading() {
    let fixture = Fixture::new().await;
    fixture.add("primary", "synthetic-one", None).await;
    fixture.take_calls();
    let mut request = json!({
        "model": "sonnet",
        "messages": [{"role":"user", "content":[
            {"type":"text","text":""},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AQID"}}
        ]}]
    });
    let available = (32 * 1024 * 1024) - request.to_string().len();
    request["messages"][0]["content"][0]["text"] = Value::String("x".repeat(available));
    let (status, _, body) = fixture.send(request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Claude Web request exceeds 32 MiB"));
    assert_eq!(steps(&fixture.take_calls()), ["bootstrap", "organizations"]);
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn preserves_web_terminal_reasons_in_buffered_and_streamed_responses() {
    let fixture = Fixture::new().await;
    fixture.add("primary", "synthetic-one", None).await;
    for reason in ["pause_turn", "refusal", "model_context_window_exceeded"] {
        fixture.reply(Reply::Stop(reason));
        let (status, _, body) = fixture.send(text_request(false)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["stop_reason"],
            reason
        );

        fixture.reply(Reply::Stop(reason));
        let (status, _, body) = fixture.send(text_request(true)).await;
        assert_eq!(status, StatusCode::OK);
        let events = Decoder::default().push(body.as_bytes()).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event["delta"]["stop_reason"] == reason)
        );
        assert_eq!(events.last().unwrap()["type"], "message_stop");
    }
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn failed_settings_and_unexpected_stream_blocks_do_not_finish_a_turn() {
    let fixture = Fixture::new().await;
    fixture.add("primary", "synthetic-one", None).await;
    fixture.take_calls();
    *fixture.upstream.settings_failure.lock().unwrap() = Some(StatusCode::BAD_GATEWAY);
    assert_eq!(
        fixture.send(text_request(false)).await.0,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        steps(&fixture.take_calls()),
        ["bootstrap", "organizations", "create", "settings"]
    );
    for reply in [Reply::Truncated, Reply::ToolBlock] {
        fixture.reply(reply);
        let (status, _, body) = fixture.send(text_request(true)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("event: error"));
        assert!(!body.contains("event: message_stop"));
        assert!(!body.contains("toolu_private"));
    }
}

#[tokio::test]
#[ignore = "requires synthetic loopback sockets"]
async fn only_definite_auth_rejection_reselects_an_account() {
    let fixture = Fixture::new().await;
    let first = fixture.add("primary", "synthetic-one", None).await;
    fixture.add("secondary", "synthetic-two", None).await;
    fixture.take_calls();

    for upstream in [StatusCode::TOO_MANY_REQUESTS, StatusCode::FORBIDDEN] {
        fixture.reply(Reply::Status(upstream));
        let (status, headers, body) = fixture.send(text_request(false)).await;
        assert_eq!(status, upstream);
        assert!(!body.contains("synthetic secret"));
        if upstream == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(headers["retry-after"], "30");
        }
        assert_eq!(
            fixture
                .take_calls()
                .iter()
                .filter(|c| c.step == "completion")
                .count(),
            1
        );
    }
    fixture.reply(Reply::Truncated);
    assert_eq!(
        fixture.send(text_request(false)).await.0,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        fixture
            .take_calls()
            .iter()
            .filter(|c| c.step == "completion")
            .count(),
        1
    );
    assert_eq!(
        fixture.store.lease(&first.id).unwrap().account.status,
        AccountStatus::Available
    );

    fixture.reply(Reply::Status(StatusCode::UNAUTHORIZED));
    assert_eq!(fixture.send(text_request(false)).await.0, StatusCode::OK);
    assert_eq!(
        fixture.store.lease(&first.id).unwrap().account.status,
        AccountStatus::NeedsLogin
    );
    let calls = fixture.take_calls();
    let completions: Vec<_> = calls.iter().filter(|c| c.step == "completion").collect();
    assert_eq!(completions.len(), 2);
    assert_eq!(completions[0].headers["cookie"], "sessionKey=synthetic-one");
    assert_eq!(completions[1].headers["cookie"], "sessionKey=synthetic-two");
}

#[test]
fn cli_rejects_malformed_session_without_network_or_secret_disclosure() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_llm-proxy"))
        .arg("--state-dir")
        .arg(dir.path())
        .args(["accounts", "add", "claude-web", "--name", "synthetic"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"synthetic-secret; other=invalid\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("Provide a valid Claude Web sessionKey on stdin"));
    assert!(!error.contains("synthetic-secret"));
    assert!(
        Store::open(dir.path())
            .unwrap()
            .list()
            .unwrap()
            .accounts
            .is_empty()
    );
}
