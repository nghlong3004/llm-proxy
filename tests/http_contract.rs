//! Loopback HTTP contracts. Run with --include-ignored outside socket-restricted sandboxes.
mod support;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use futures_util::TryStreamExt;
use llm_proxy::{
    adapters::outbound::accounts::Store,
    adapters::outbound::codex::auth::{AuthClient, RefreshError},
    adapters::outbound::codex::client::Codex,
    adapters::outbound::codex::config::CodexConfig,
    config::Config,
    config::Providers,
    domain::account::{AccountStatus, Credential},
    domain::*,
    ports::llm_provider::Provider,
};
use serde_json::{Value, json};
type CapturedRequest = Arc<Mutex<Option<(HeaderMap, Value)>>>;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
fn credential(user: &str, expires_at: u64) -> Credential {
    Credential {
        access_token: format!("access-{user}"),
        refresh_token: format!("refresh-{user}"),
        id_token: None,
        expires_at,
        subject: user.into(),
        account_id: "team".into(),
        generation: String::new(),
    }
}

#[tokio::test]
async fn codex_rejects_other_providers_even_when_their_credentials_are_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let other = store
        .login_for("legacy", "other", credential("other", u64::MAX))
        .unwrap();
    let auth = AuthClient::with_issuer("http://127.0.0.1:1".into()).unwrap();
    let result = auth.refresh(&store, &other.id, None).await;
    assert!(matches!(result, Err(RefreshError::Other(_))));
    assert_eq!(
        store.list().unwrap().accounts[0].status,
        AccountStatus::Available
    );
}

async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, server)
}
#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn parallel_refresh_is_single_flight_and_preserves_rotated_refresh_token() {
    let count = Arc::new(AtomicUsize::new(0));
    async fn refresh(State(count): State<Arc<AtomicUsize>>, body: String) -> Json<Value> {
        assert!(body.contains("grant_type=refresh_token"));
        count.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        Json(json!({"access_token":"renewed","refresh_token":"rotated","expires_in":3600}))
    }
    let (url, server) = serve(
        Router::new()
            .route("/oauth/token", post(refresh))
            .with_state(count.clone()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("a", credential("a", 0)).unwrap();
    let auth = AuthClient::with_issuer(url).unwrap();
    let mut tasks = vec![];
    for _ in 0..8 {
        let store = store.clone();
        let auth = auth.clone();
        let id = a.id.clone();
        tasks.push(tokio::spawn(async move {
            auth.refresh(&store, &id, None).await.unwrap()
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().access_token, "renewed");
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        store.lease(&a.id).unwrap().credential.refresh_token,
        "rotated"
    );
    server.abort();
}
#[derive(Clone, Default)]
struct PausedRefresh {
    count: Arc<AtomicUsize>,
    rotated: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}
async fn paused_refresh(State(state): State<PausedRefresh>) -> axum::response::Response {
    let first = state.count.fetch_add(1, Ordering::SeqCst) == 0;
    let stream = async_stream::stream! {
        yield Ok::<_, std::convert::Infallible>(Bytes::from_static(b"{\"access_token\":\"renewed\","));
        if first {
            state.rotated.notify_one();
            state.release.notified().await;
        }
        yield Ok(Bytes::from_static(b"\"refresh_token\":\"rotated\",\"expires_in\":3600}"));
    };
    (
        [("content-type", "application/json")],
        Body::from_stream(stream),
    )
        .into_response()
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn cancelled_refresh_caller_does_not_lose_rotation_or_release_single_flight() {
    let state = PausedRefresh::default();
    let (url, server) = serve(
        Router::new()
            .route("/oauth/token", post(paused_refresh))
            .with_state(state.clone()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let account = store.login("a", credential("a", 0)).unwrap();
    let auth = AuthClient::with_issuer(url).unwrap();
    let caller = {
        let auth = auth.clone();
        let store = store.clone();
        let id = account.id.clone();
        tokio::spawn(async move { auth.refresh(&store, &id, None).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), state.rotated.notified())
        .await
        .unwrap();
    caller.abort();
    assert!(matches!(caller.await, Err(error) if error.is_cancelled()));
    let second = {
        let auth = auth.clone();
        let store = store.clone();
        let id = account.id.clone();
        tokio::spawn(async move { auth.refresh(&store, &id, None).await })
    };
    state.release.notify_one();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(2), second)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .refresh_token,
        "rotated"
    );
    assert_eq!(
        state.count.load(Ordering::SeqCst),
        1,
        "cancel must not release the refresh single-flight lock before persistence"
    );
    assert_eq!(
        store.lease(&account.id).unwrap().credential.refresh_token,
        "rotated"
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn registry_shutdown_drains_cancelled_rotation_and_closes_refresh_admission() {
    use llm_proxy::ports::llm_provider::ProviderRegistry;
    let state = PausedRefresh::default();
    let (url, server) = serve(
        Router::new()
            .route("/oauth/token", post(paused_refresh))
            .with_state(state.clone()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let account = store.login("a", credential("a", 0)).unwrap();
    let auth = AuthClient::with_issuer(url).unwrap();
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(
        Codex::with_auth(store.clone(), Default::default(), auth.clone()).unwrap(),
    ));
    let caller = {
        let auth = auth.clone();
        let store = store.clone();
        let id = account.id.clone();
        tokio::spawn(async move { auth.refresh(&store, &id, None).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), state.rotated.notified())
        .await
        .unwrap();
    caller.abort();
    let _ = caller.await;
    let mut drain = tokio::spawn(async move { providers.shutdown().await });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut drain)
            .await
            .is_err(),
        "shutdown must wait for the rotated response body and persistence"
    );
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            auth.refresh(&store, &account.id, None)
        )
        .await
        .unwrap()
        .is_err()
    );
    state.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(2), drain)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.lease(&account.id).unwrap().credential.refresh_token,
        "rotated"
    );
    assert_eq!(state.count.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn rotation_finishing_after_relogin_or_removal_never_overwrites_or_resurrects() {
    for remove in [false, true] {
        let state = PausedRefresh::default();
        let (url, server) = serve(
            Router::new()
                .route("/oauth/token", post(paused_refresh))
                .with_state(state.clone()),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let selected = store.login("a", credential("a", 0)).unwrap();
        let auth = AuthClient::with_issuer(url).unwrap();
        let caller = {
            let auth = auth.clone();
            let store = store.clone();
            let selected = selected.clone();
            tokio::spawn(async move {
                auth.refresh_for_generation(&store, &selected.id, &selected.generation, None)
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), state.rotated.notified())
            .await
            .unwrap();
        if remove {
            store.remove(&selected.id).unwrap();
        } else {
            let mut replacement = credential("a", u64::MAX);
            replacement.refresh_token = "replacement-refresh".into();
            store.login("new", replacement).unwrap();
        }
        state.release.notify_one();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), caller)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(RefreshError::AccountChanged)));
        auth.shutdown().await;
        let registry = store.list().unwrap();
        if remove {
            assert!(registry.accounts.is_empty());
            assert_eq!(
                std::fs::read_dir(dir.path().join("credentials"))
                    .unwrap()
                    .count(),
                0
            );
        } else {
            assert_ne!(registry.accounts[0].generation, selected.generation);
            assert_eq!(
                store.lease(&selected.id).unwrap().credential.refresh_token,
                "replacement-refresh"
            );
            assert_eq!(
                std::fs::read_dir(dir.path().join("credentials"))
                    .unwrap()
                    .count(),
                1
            );
        }
        server.abort();
    }
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn http_sse_transport_headers_and_fragmented_utf8_follow_the_native_contract() {
    let captured = Arc::new(Mutex::new(None));
    async fn responses(
        State(captured): State<CapturedRequest>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        *captured.lock().unwrap() = Some((headers, body));
        let text = concat!(
            "data: {\"type\":\"response.created\"}\r\n\r\n",
            "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"Việt 🦀\"}\r\n\r\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}}\r\n\r\n"
        );
        let chunks = text
            .as_bytes()
            .iter()
            .map(|b| Ok::<Bytes, std::convert::Infallible>(Bytes::copy_from_slice(&[*b])))
            .collect::<Vec<_>>();
        (
            [("content-type", "text/event-stream")],
            Body::from_stream(futures_util::stream::iter(chunks)),
        )
            .into_response()
    }
    let (url, server) = serve(
        Router::new()
            .route("/responses", post(responses))
            .with_state(captured.clone()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("a", credential("a", u64::MAX)).unwrap();
    let config = Config {
        providers: Providers {
            codex: CodexConfig {
                models: [("sonnet".into(), "gpt-5.5".into())].into(),
                endpoint: format!("{url}/responses"),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let provider = Codex::new(store, config.providers.codex.clone()).unwrap();
    use llm_proxy::ports::protocol_adapter::ProtocolAdapter;
    let request = llm_proxy::adapters::inbound::http::anthropic::Messages
        .decode(json!({"model":"sonnet","messages":[{"role":"user","content":"hello"}]}))
        .unwrap();
    let events = provider
        .generate(
            Arc::new(request.clone()),
            Arc::new(
                config
                    .routing()
                    .resolve_route(&request.model, None)
                    .unwrap(),
            ),
            a.identity(),
            RequestContext {
                request_id: "request".into(),
                session_id: Some("session".into()),
            },
        )
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event,GenerationEvent::TextDelta{text,..}if text=="Việt 🦀"))
    );
    let (headers, body) = captured.lock().unwrap().take().unwrap();
    assert_eq!(headers["authorization"], "Bearer access-a");
    assert_eq!(headers["chatgpt-account-id"], "team");
    assert_eq!(headers["session-id"], "session");
    assert_eq!(body["model"], "gpt-5.5");
    assert_eq!(body["store"], false);
    assert!(matches!(
        events.last(),
        Some(GenerationEvent::Finish { .. })
    ));
    server.abort();
}
#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn refresh_revocation_marks_only_the_rejected_account() {
    let (url, server) = serve(Router::new().route(
        "/oauth/token",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid_grant"})),
            )
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("a", credential("a", 0)).unwrap();
    let b = store.login("b", credential("b", u64::MAX)).unwrap();
    assert!(
        AuthClient::with_issuer(url)
            .unwrap()
            .refresh(&store, &a.id, None)
            .await
            .is_err()
    );
    let registry = store.list().unwrap();
    assert_eq!(registry.accounts[0].status, AccountStatus::NeedsLogin);
    assert_eq!(registry.accounts[1].status, AccountStatus::Available);
    assert_eq!(
        store
            .select_at(
                &std::collections::HashSet::new(),
                llm_proxy::domain::time::now()
            )
            .unwrap()
            .account
            .id,
        b.id
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn anthropic_http_request_fails_over_to_codex_account_b_and_stays_there() {
    use llm_proxy::adapters::outbound::codex::reasoning::ReasoningSigner;
    use llm_proxy::{adapters::inbound::http::router, ports::llm_provider::ProviderRegistry};
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    async fn upstream(
        State(attempts): State<Arc<Mutex<Vec<String>>>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        let authorization = headers["authorization"].to_str().unwrap().to_owned();
        assert_ne!(authorization, "Bearer INCOMING_LOCAL_SECRET");
        attempts.lock().unwrap().push(authorization.clone());
        assert_eq!(body["model"], "gpt-5.5");
        assert_eq!(body["input"][1]["role"], "developer");
        assert_eq!(
            body["input"][1]["content"][0]["text"],
            "in-turn instruction"
        );
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 5);
        assert_eq!(input[3]["type"], "function_call");
        assert_eq!(input[3]["call_id"], "call_read");
        assert_eq!(input[4]["type"], "function_call_output");
        assert_eq!(input[4]["call_id"], "call_read");
        assert_eq!(input[4]["output"], "fixture result");
        if authorization == "Bearer access-a" {
            assert_eq!(input[2]["type"], "reasoning");
            assert_eq!(input[2]["encrypted_content"], "synthetic reasoning");
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error":{"code":"usage_limit_reached","resets_in_seconds":3600}})),
            )
                .into_response();
        }
        assert_eq!(authorization, "Bearer access-b");
        assert!(
            input
                .iter()
                .all(|item| item.get("encrypted_content").is_none())
        );
        assert_eq!(input[2]["role"], "assistant");
        assert_eq!(
            input[2]["content"][0]["text"],
            "Prior reasoning summary:\nRead fixture"
        );
        ([("content-type", "text/event-stream")], concat!(
            "data: {\"type\":\"response.created\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"ACCOUNT_B_OK\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n"
        )).into_response()
    }
    let (upstream_url, upstream_server) = serve(
        Router::new()
            .route("/responses", post(upstream))
            .with_state(attempts.clone()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("a", credential("a", u64::MAX)).unwrap();
    let b = store.login("b", credential("b", u64::MAX)).unwrap();
    let signature = ReasoningSigner::new(store.reasoning_key().unwrap())
        .sign(
            &a.id,
            &a.generation,
            "gpt-5.5",
            "rs_read",
            "synthetic reasoning",
        )
        .unwrap();
    let config = Config {
        providers: Providers {
            codex: CodexConfig {
                models: [("sonnet".into(), "gpt-5.5".into())].into(),
                endpoint: format!("{upstream_url}/responses"),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut registry = ProviderRegistry::default();
    registry.register(Arc::new(
        Codex::new(store.clone(), config.providers.codex.clone()).unwrap(),
    ));
    let (proxy_url, proxy_server) = serve(router(llm_proxy::bootstrap::http_state(
        store.clone(),
        config,
        registry,
    )))
    .await;
    let client = reqwest::Client::new();
    for stream in [false, true] {
        let response = client
            .post(format!("{proxy_url}/v1/messages"))
            .bearer_auth("INCOMING_LOCAL_SECRET")
            .json(&json!({
                "model": "sonnet",
                "stream": stream,
                "messages": [
                    {"role": "user", "content": "hello"},
                    {"role": "system", "content": [{"type": "text", "text": "in-turn instruction"}]},
                    {"role": "assistant", "content": [
                        {"type": "thinking", "thinking": "Read fixture", "signature": signature},
                        {"type": "tool_use", "id": "call_read", "name": "Read", "input": {}}
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "call_read", "content": "fixture result"}
                    ]}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key("x-request-id"));
        let text = response.text().await.unwrap();
        if stream {
            assert!(text.contains("event: message_stop"));
            assert!(text.contains("ACCOUNT_B_OK"));
        } else {
            let body: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(body["content"][0]["text"], "ACCOUNT_B_OK");
            assert_eq!(body["usage"]["output_tokens"], 2);
        }
    }
    assert_eq!(
        *attempts.lock().unwrap(),
        ["Bearer access-a", "Bearer access-b", "Bearer access-b"]
    );
    assert_eq!(store.list().unwrap().active["codex"], b.id);
    proxy_server.abort();
    upstream_server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn messages_http_requests_use_full_responses_contract() {
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/codex/raine-contract.json")).unwrap();
    for fixture in fixtures
        .into_iter()
        .filter(|fixture| fixture["lite"] == false)
    {
        async fn upstream(
            State(expected): State<Value>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> axum::response::Response {
            assert_eq!(
                body, expected["expected"],
                "native request differs from reference translator"
            );
            assert!(!headers.contains_key("x-openai-internal-codex-responses-lite"));
            assert_eq!(headers["originator"], "llm-proxy");
            for name in ["x-codex-beta-features", "x-codex-window-id"] {
                assert_eq!(
                    headers[name].to_str().unwrap(),
                    expected["expected_headers"][name].as_str().unwrap(),
                    "header {name}"
                );
            }
            ([("content-type", "text/event-stream")], concat!(
                "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"CONTRACT_OK\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{}}\n\n"
            )).into_response()
        }
        let (url, server) = serve(
            Router::new()
                .route("/responses", post(upstream))
                .with_state(fixture.clone()),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let account = store.login("fake", credential("fake", u64::MAX)).unwrap();
        let config = Config {
            providers: Providers {
                codex: CodexConfig {
                    models: [("sonnet".into(), fixture["model"].as_str().unwrap().into())].into(),
                    endpoint: format!("{url}/responses"),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let provider = Codex::new(store, config.providers.codex.clone()).unwrap();
        use llm_proxy::ports::protocol_adapter::ProtocolAdapter;
        let request = llm_proxy::adapters::inbound::http::anthropic::Messages
            .decode(fixture["input"].clone())
            .unwrap();
        let events = provider
            .generate(
                Arc::new(request.clone()),
                Arc::new(
                    config
                        .routing()
                        .resolve_route(&request.model, None)
                        .unwrap(),
                ),
                account.identity(),
                RequestContext {
                    request_id: "contract-request".into(),
                    session_id: Some("contract-session".into()),
                },
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(events.iter().any(
            |event| matches!(event,GenerationEvent::TextDelta{text,..} if text == "CONTRACT_OK")
        ));
        server.abort();
    }
}

#[tokio::test]
async fn corrupt_selected_credential_is_storage_failure_not_reselection_or_transport() {
    use llm_proxy::{domain::error::FailureKind, ports::protocol_adapter::ProtocolAdapter};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let account = store.login("a", credential("a", 0)).unwrap();
    let path = dir
        .path()
        .join("credentials")
        .join(format!("{}-{}.json", account.id, account.generation));
    std::fs::write(path, b"invalid json").unwrap();
    let config = Config {
        providers: support::mapped("codex", &[("sonnet", "gpt-5.5")]),
        ..Default::default()
    };
    let provider = Codex::new(store, config.providers.codex.clone()).unwrap();
    let request = llm_proxy::adapters::inbound::http::anthropic::Messages
        .decode(json!({"model":"sonnet","messages":[{"role":"user","content":"synthetic"}]}))
        .unwrap();
    let error = match provider
        .generate(
            Arc::new(request.clone()),
            Arc::new(
                config
                    .routing()
                    .resolve_route(&request.model, None)
                    .unwrap(),
            ),
            account.identity(),
            RequestContext {
                request_id: "corrupt".into(),
                session_id: None,
            },
        )
        .await
    {
        Ok(_) => panic!("corrupt storage must stop dispatch"),
        Err(error) => error,
    };
    assert_eq!(error.kind, FailureKind::Storage);
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn selected_removed_or_replaced_account_is_not_transport_or_refreshed() {
    use llm_proxy::{domain::error::FailureKind, ports::protocol_adapter::ProtocolAdapter};
    let calls = Arc::new(AtomicUsize::new(0));
    async fn unexpected(State(calls): State<Arc<AtomicUsize>>) -> StatusCode {
        calls.fetch_add(1, Ordering::SeqCst);
        StatusCode::INTERNAL_SERVER_ERROR
    }
    let (url, server) = serve(
        Router::new()
            .route("/oauth/token", post(unexpected))
            .route("/responses", post(unexpected))
            .with_state(calls.clone()),
    )
    .await;
    for remove in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let selected = store.login("selected", credential("a", 0)).unwrap();
        if remove {
            store.remove(&selected.id).unwrap();
        } else {
            store.login("replacement", credential("a", 0)).unwrap();
        }
        let config = Config {
            providers: Providers {
                codex: CodexConfig {
                    models: [("sonnet".into(), "gpt-5.5".into())].into(),
                    endpoint: format!("{url}/responses"),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let provider = Codex::with_auth(
            store,
            config.providers.codex.clone(),
            AuthClient::with_issuer(url.clone()).unwrap(),
        )
        .unwrap();
        let request = llm_proxy::adapters::inbound::http::anthropic::Messages
            .decode(json!({"model":"sonnet","messages":[{"role":"user","content":"synthetic"}]}))
            .unwrap();
        let error = match provider
            .generate(
                Arc::new(request.clone()),
                Arc::new(
                    config
                        .routing()
                        .resolve_route(&request.model, None)
                        .unwrap(),
                ),
                selected.identity(),
                RequestContext {
                    request_id: "mutation".into(),
                    session_id: None,
                },
            )
            .await
        {
            Ok(_) => panic!("stale selection must not dispatch"),
            Err(error) => error,
        };
        assert_eq!(error.kind, FailureKind::AccountChanged);
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a stale selection must not refresh a newer login"
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn native_validation_failure_preserves_status_and_safe_parameter_without_body_echoes() {
    let (url, server) = serve(Router::new().route("/responses", post(|| async {
        (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error":{"code":"unsupported_parameter","param":"reasoning.context","message":"SECRET_UPSTREAM_PROMPT_OR_TOKEN"}})))
    }))).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let account = store.login("fake", credential("fake", u64::MAX)).unwrap();
    let config = Config {
        providers: Providers {
            codex: CodexConfig {
                models: [("sonnet".into(), "gpt-6.1-sol".into())].into(),
                endpoint: format!("{url}/responses"),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let provider = Codex::new(store, config.providers.codex.clone()).unwrap();
    use llm_proxy::ports::protocol_adapter::ProtocolAdapter;
    let request = llm_proxy::adapters::inbound::http::anthropic::Messages
        .decode(json!({"model":"sonnet","messages":[{"role":"user","content":"synthetic"}]}))
        .unwrap();
    let error = match provider
        .generate(
            Arc::new(request.clone()),
            Arc::new(
                config
                    .routing()
                    .resolve_route(&request.model, None)
                    .unwrap(),
            ),
            account.identity(),
            RequestContext {
                request_id: "contract-request".into(),
                session_id: None,
            },
        )
        .await
    {
        Ok(_) => panic!("expected native rejection"),
        Err(error) => error,
    };
    assert_eq!(error.upstream_status, Some(422));
    assert_eq!(error.upstream_parameter, Some("reasoning.context"));
    assert_eq!(error.code, "upstream_unsupported_parameter");
    assert!(!format!("{error:?}").contains("SECRET_UPSTREAM"));
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn definite_401_refresh_resend_spends_the_same_http_request_budget() {
    #[derive(Clone, Default)]
    struct Counts {
        sends: Arc<AtomicUsize>,
        refreshes: Arc<AtomicUsize>,
    }
    async fn inference(
        State(counts): State<Counts>,
        headers: HeaderMap,
    ) -> axum::response::Response {
        counts.sends.fetch_add(1, Ordering::SeqCst);
        if headers["authorization"] == "Bearer access-synthetic" {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"code":"invalid_token"}})),
            )
                .into_response();
        }
        assert_eq!(headers["authorization"], "Bearer renewed");
        (
            [("content-type", "text/event-stream")],
            concat!(
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_refresh\"}}\r\n\r\n",
                "data: {\"type\":\"response.completed\",\r\n",
                "data: \"response\":{\"id\":\"resp_refresh\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"msg_refresh\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"Việt 🦀\",\"annotations\":[]}]}]}}\r\n\r\n",
            ),
        ).into_response()
    }
    async fn refresh(State(counts): State<Counts>) -> Json<Value> {
        counts.refreshes.fetch_add(1, Ordering::SeqCst);
        Json(json!({"access_token":"renewed","refresh_token":"rotated","expires_in":3600}))
    }
    for max_sends in [1, 2] {
        let counts = Counts::default();
        let (url, server) = serve(
            Router::new()
                .route("/responses", post(inference))
                .route("/oauth/token", post(refresh))
                .with_state(counts.clone()),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store
            .login("synthetic", credential("synthetic", u64::MAX))
            .unwrap();
        let config = Config {
            providers: Providers {
                codex: CodexConfig {
                    endpoint: format!("{url}/responses"),
                    ..Default::default()
                },
                ..Default::default()
            },
            recovery: llm_proxy::config::RecoveryConfig {
                max_inference_dispatches: max_sends,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut providers = llm_proxy::ports::llm_provider::ProviderRegistry::default();
        providers.register(Arc::new(
            Codex::with_auth(
                store.clone(),
                config.providers.codex.clone(),
                AuthClient::with_issuer(url).unwrap(),
            )
            .unwrap(),
        ));
        let app = llm_proxy::adapters::inbound::http::router(llm_proxy::bootstrap::http_state(
            store, config, providers,
        ));
        let response = tower::ServiceExt::oneshot(
            app,
            axum::http::Request::post("/v1/responses")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"model":"gpt-5.5","input":"fixture"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(counts.sends.load(Ordering::SeqCst), max_sends);
        if max_sends == 1 {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(body["error"]["code"], "inference_dispatch_limit");
            assert_eq!(counts.refreshes.load(Ordering::SeqCst), 0);
        } else {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["output"][0]["content"][0]["text"], "Việt 🦀");
            assert_eq!(counts.refreshes.load(Ordering::SeqCst), 1);
        }
        server.abort();
    }
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn malformed_sse_after_semantic_output_stays_postcommit_even_in_one_chunk() {
    let (url, server) = serve(Router::new().route("/responses", post(|| async {
        ([("content-type", "text/event-stream")], concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_chunk\"}}\n\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"msg_chunk\",\"role\":\"assistant\",\"content\":[]}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"item_id\":\"msg_chunk\",\"delta\":\"partial\"}\n\n",
            "data: not-json\n\n",
        ))
    }))).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .login("synthetic", credential("synthetic", u64::MAX))
        .unwrap();
    let config = Config {
        providers: Providers {
            codex: CodexConfig {
                endpoint: format!("{url}/responses"),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut providers = llm_proxy::ports::llm_provider::ProviderRegistry::default();
    providers.register(Arc::new(
        Codex::with_auth(
            store.clone(),
            config.providers.codex.clone(),
            AuthClient::with_issuer(url).unwrap(),
        )
        .unwrap(),
    ));
    let app = llm_proxy::adapters::inbound::http::router(llm_proxy::bootstrap::http_state(
        store, config, providers,
    ));
    let request = axum::http::Request::post("/v1/responses")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"model":"gpt-5.5","input":"fixture","stream":true}"#,
        ))
        .unwrap();
    let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body = std::str::from_utf8(&bytes).unwrap();
    assert!(body.contains("event: response.output_text.delta\n"));
    assert!(body.contains("event: response.failed\n"));
    assert!(!body.contains("event: response.completed\n"));
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets; run cargo test -- --include-ignored on the host"]
async fn native_relay_rotates_only_before_output_and_returns_the_same_public_json() {
    async fn upstream(
        State(attempts): State<Arc<Mutex<Vec<String>>>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let account = headers["authorization"].to_str().unwrap();
        attempts.lock().unwrap().push(account.into());
        assert_eq!(body["model"], "target");
        assert_eq!(body["stream"], true);
        assert!(!headers.contains_key("x-openai-internal-codex-responses-lite"));
        let quota = json!({
            "type": "response.failed",
            "response": {"error": {
                "code": "usage_limit_reached", "message": "PRIVATE", "resets_in_seconds": 3600
            }}
        });
        let mut events = vec![json!({
            "type": "response.created",
            "response": {
                "id": if account == "Bearer access-a" { "resp_discarded" } else { "resp_public" },
                "model": "target", "created_at": 123, "instructions": "PRIVATE", "output": ["PRIVATE"]
            }
        })];
        if account == "Bearer access-a" && body["instructions"] == "rotate" {
            events.push(quota);
        } else {
            events.extend([
                json!({
                    "type": "response.output_item.added", "output_index": 0,
                    "item": {
                        "type": "message", "id": "msg", "phase": "commentary",
                        "content": [], "private": "PRIVATE"
                    }
                }),
                json!({
                    "type": "response.content_part.added", "output_index": 0,
                    "item_id": "msg", "content_index": 0,
                    "part": {"type": "output_text", "text": "", "logprobs": [], "debug": "PRIVATE"}
                }),
                json!({
                    "type": "response.output_text.delta", "output_index": 0,
                    "item_id": "msg", "content_index": 0,
                    "delta": "", "encrypted_content": "PRIVATE"
                }),
                json!({
                    "type": "response.output_text.delta", "output_index": 0,
                    "item_id": "msg", "content_index": 0,
                    "delta": "answer", "annotation": {"debug": "PRIVATE"}
                }),
            ]);
            if body["instructions"] == "after" {
                events.push(quota);
            } else {
                events.extend([
                    json!({
                        "type": "response.output_item.done", "output_index": 0,
                        "item": {"type": "message", "id": "msg", "content": [
                            {"type": "output_text", "text": "answer", "private": "PRIVATE"}
                        ]}
                    }),
                    json!({
                        "type": "response.completed",
                        "response": {
                            "id": "resp_public", "model": "target", "completed_at": 124,
                            "end_turn": true, "metadata": {"account": "PRIVATE"},
                            "usage": {
                                "input_tokens": 5, "output_tokens": 2,
                                "output_tokens_details": {"reasoning_tokens": 1, "debug": "PRIVATE"}
                            }
                        }
                    }),
                ]);
            }
        }
        let stream = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect::<String>();
        ([("content-type", "text/event-stream")], stream)
    }
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let (url, server) = serve(
        Router::new()
            .route("/responses", post(upstream))
            .with_state(attempts.clone()),
    )
    .await;
    for after in [true, false] {
        attempts.lock().unwrap().clear();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.login("a", credential("a", u64::MAX)).unwrap();
        store.login("b", credential("b", u64::MAX)).unwrap();
        let mut config: Config =
            toml::from_str("[providers.codex.models]\nclient = 'target'").unwrap();
        config.providers.codex.endpoint = format!("{url}/responses");
        let mut providers = llm_proxy::ports::llm_provider::ProviderRegistry::default();
        providers.register(Arc::new(
            Codex::new(store.clone(), config.providers.codex.clone()).unwrap(),
        ));
        let app = llm_proxy::adapters::inbound::http::router(llm_proxy::bootstrap::http_state(
            store, config, providers,
        ));
        let mut terminal = Value::Null;
        for stream in [true, false] {
            let request = axum::http::Request::post("/v1/responses")
                .header("content-type", "application/json")
                .header("x-openai-internal-codex-responses-lite", "true")
                .body(Body::from(
                    json!({
                        "model": "client", "stream": stream, "input": "fixture",
                        "instructions": if after { "after" } else { "rotate" }
                    })
                    .to_string(),
                ))
                .unwrap();
            let response = tower::ServiceExt::oneshot(app.clone(), request)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(!text.contains("PRIVATE"));
            if !stream {
                assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), terminal);
                continue;
            }
            let frames: Vec<Value> = text
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|data| serde_json::from_str(data).unwrap())
                .collect();
            for (i, frame) in frames.iter().enumerate() {
                assert_eq!(frame["sequence_number"], i);
            }
            assert_eq!(frames[3]["part"]["logprobs"], json!([]));
            assert_eq!(frames[4]["delta"], "");
            assert_eq!(frames[5]["delta"], "answer");
            let last = frames.last().unwrap();
            if after {
                assert_eq!(last["type"], "response.failed");
                assert_eq!(*attempts.lock().unwrap(), ["Bearer access-a"]);
                break;
            }
            assert!(!text.contains("resp_discarded"));
            assert_eq!(last["type"], "response.completed");
            terminal = last["response"].clone();
            assert_eq!(terminal["model"], "client");
            assert_eq!(terminal["created_at"], 123);
            assert_eq!(terminal["completed_at"], 124);
            assert_eq!(terminal["end_turn"], true);
            assert_eq!(terminal["output"][0]["phase"], "commentary");
            assert_eq!(terminal["output"][0]["content"][0]["text"], "answer");
            assert_eq!(
                terminal["usage"]["output_tokens_details"]["reasoning_tokens"],
                1
            );
        }
        if !after {
            assert_eq!(
                *attempts.lock().unwrap(),
                ["Bearer access-a", "Bearer access-b", "Bearer access-b"]
            );
        }
    }
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn websocket_warmup_and_continuation_are_local_to_one_connection_and_model() {
    use futures_util::{SinkExt, StreamExt};
    use llm_proxy::{
        adapters::inbound::http::router, bootstrap, ports::llm_provider::ProviderRegistry,
    };
    use tokio_tungstenite::{
        MaybeTlsStream, WebSocketStream, connect_async,
        tungstenite::{Error, Message, client::IntoClientRequest},
    };

    type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
    async fn read(socket: &mut Socket) -> Value {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(frame.to_text().unwrap()).unwrap()
    }
    async fn send(socket: &mut Socket, body: &Value) {
        socket.send(Message::text(body.to_string())).await.unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.login("a", credential("a", u64::MAX)).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let opens = calls.clone();
    let upstream = Router::new().route(
        "/responses",
        axum::routing::get(
            move |headers: HeaderMap, upgrade: axum::extract::ws::WebSocketUpgrade| async move {
                assert_eq!(headers["authorization"], "Bearer access-a");
                assert_eq!(headers["openai-beta"], "responses_websockets=2026-02-06");
                assert_eq!(headers["x-openai-internal-codex-responses-lite"], "true");
                assert_eq!(opens.fetch_add(1, Ordering::SeqCst), 0);
                upgrade.on_upgrade(|mut socket| async move {
                    for index in 0..2 {
                        let wire = socket.recv().await.unwrap().unwrap();
                        let body: Value = serde_json::from_str(wire.to_text().unwrap()).unwrap();
                        assert_eq!(body["type"], "response.create");
                        assert_eq!(body["model"], "gpt-5.5");
                        assert_eq!(body["generate"], index != 0);
                        assert!(body.get("client_metadata").is_none());
                        if index == 1 {
                            assert_eq!(body["previous_response_id"], "resp_0");
                            assert_eq!(
                                body["input"],
                                json!([{"type":"future_output","raw":"delta"}])
                            );
                            assert_eq!(body["future_option"], json!({"version":2}));
                        }
                        for ty in ["response.created", "response.completed"] {
                            let reply = json!({
                                "type":ty,
                                "response":{"id":format!("resp_{index}"),"output":[]}
                            });
                            socket
                                .send(axum::extract::ws::Message::Text(reply.to_string().into()))
                                .await
                                .unwrap();
                        }
                    }
                })
            },
        ),
    );
    let (origin, upstream_server) = serve(upstream).await;
    let config = Config {
        providers: Providers {
            codex: CodexConfig {
                endpoint: format!("{origin}/responses"),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Config::default()
    };
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(
        Codex::new(store.clone(), config.providers.codex.clone()).unwrap(),
    ));
    let state = bootstrap::http_state(store, config, providers);
    let (url, server) = serve(router(state.clone())).await;
    let endpoint = format!("{}/v1/responses", url.replace("http://", "ws://"));
    let mut browser = endpoint.as_str().into_client_request().unwrap();
    browser
        .headers_mut()
        .insert("origin", "https://example.invalid".parse().unwrap());
    assert!(matches!(connect_async(browser).await, Err(Error::Http(r)) if r.status() == 403));

    let mut client = endpoint.as_str().into_client_request().unwrap();
    client
        .headers_mut()
        .insert("authorization", "Bearer client-secret".parse().unwrap());
    let (mut first, _) = connect_async(client).await.unwrap();
    let (mut second, _) = connect_async(&endpoint).await.unwrap();
    let mut body = json!({
        "type":"response.create", "model":"gpt-5.5", "generate":false, "input":[],
        "client_metadata":{
            "ws_request_header_x_openai_internal_codex_responses_lite":"true",
            "ws_request_header_authorization":"untrusted"
        }
    });
    send(&mut first, &body).await;
    let start = read(&mut first).await;
    assert_eq!(start["type"], "response.created");
    assert_eq!(read(&mut first).await["type"], "response.in_progress");
    let done = read(&mut first).await;
    assert_eq!(done["response"]["id"], "resp_0");
    assert_eq!(done["type"], "response.completed");
    assert_eq!(done["response"]["id"], start["response"]["id"]);
    body["previous_response_id"] = done["response"]["id"].clone();
    body["input"] = json!([{"type":"future_output","raw":"delta"}]);
    body["future_option"] = json!({"version":2});
    body["generate"] = json!(true);
    body["client_metadata"] = Value::Null;
    send(&mut second, &body).await;
    let error = read(&mut second).await;
    assert_eq!(error["error"]["code"], "previous_response_not_found");
    assert!(error["request_id"].is_string());

    send(&mut first, &body).await;
    assert_eq!(read(&mut first).await["type"], "response.created");
    assert_eq!(read(&mut first).await["type"], "response.in_progress");
    let next = read(&mut first).await;
    assert_eq!(next["response"]["id"], "resp_1");
    assert_ne!(next["response"]["id"], done["response"]["id"]);
    body["previous_response_id"] = next["response"]["id"].clone();
    body["model"] = json!("gpt-5.4");
    send(&mut first, &body).await;
    assert_eq!(
        read(&mut first).await["error"]["code"],
        "previous_response_not_found"
    );

    for invalid in [
        json!({"type":"response.create","model":"gpt-5.5","generate":false,"input":[],"store":true}),
        json!({"type":"response.create","model":"gpt-5.5","stream":false,"input":[]}),
        json!({"type":"response.create","model":"gpt-5.5","input":[],"previous_response_id":false}),
        json!({"type":"unsupported"}),
    ] {
        send(&mut second, &invalid).await;
        let error = read(&mut second).await;
        assert_eq!(error["type"], "error");
        assert_eq!(error["error"]["status"], 400);
    }
    state.shutdown();
    let closed = tokio::time::timeout(std::time::Duration::from_secs(2), first.next())
        .await
        .unwrap();
    assert!(matches!(
        closed,
        None | Some(Err(_) | Ok(Message::Close(_)))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    upstream_server.abort();
    server.abort();
}

async fn websocket_proxy(
    store: Store,
    upstream: &tokio::net::TcpListener,
) -> (String, tokio::task::JoinHandle<()>) {
    use llm_proxy::{
        adapters::inbound::http::router, bootstrap, ports::llm_provider::ProviderRegistry,
    };
    let config = Config {
        providers: Providers {
            codex: CodexConfig {
                endpoint: format!("http://{}/responses", upstream.local_addr().unwrap()),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Config::default()
    };
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(
        Codex::new(store.clone(), config.providers.codex.clone()).unwrap(),
    ));
    let (url, server) = serve(router(bootstrap::http_state(store, config, providers))).await;
    let endpoint = format!("{}/v1/responses", url.replace("http://", "ws://"));
    (endpoint, server)
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn websocket_retries_require_a_transient_handshake_and_zero_dispatches() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::{
        io::AsyncWriteExt,
        net::TcpListener,
        time::{Duration, timeout},
    };
    use tokio_tungstenite::{accept_async, connect_async, tungstenite::Message};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.login("a", credential("a", u64::MAX)).unwrap();
    store.login("b", credential("b", u64::MAX)).unwrap();
    let (endpoint, server) = websocket_proxy(store, &listener).await;
    let (mut client, _) = connect_async(endpoint).await.unwrap();
    let full = json!({"type": "response.create", "model": "gpt-5.5", "input": "fixture"});

    timeout(Duration::from_secs(5), async {
        client.send(Message::text(full.to_string())).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        drop(tcp);
        let frame = client.next().await.unwrap().unwrap();
        let error: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(error["status"], 502);
        assert_eq!(error["error"]["code"], "upstream_transport_error");

        for (status, dispatched, outer) in [
            (503, false, 502),
            (403, false, 400),
            (429, false, 400),
            (503, true, 400),
        ] {
            client.send(Message::text(full.to_string())).await.unwrap();
            if dispatched {
                // A quota rejection moves this create to another account. Its new
                // handshake must not reset the shared inference dispatch counter.
                let (tcp, _) = listener.accept().await.unwrap();
                let mut first = accept_async(tcp).await.unwrap();
                assert!(first.next().await.unwrap().unwrap().is_text());
                let quota = json!({
                    "type": "response.failed",
                    "response": {"error": {"code": "usage_limit_reached", "resets_in_seconds": 3600}}
                });
                first.send(Message::text(quota.to_string())).await.unwrap();
            }
            let (mut tcp, _) = listener.accept().await.unwrap();
            let rejection =
                format!("HTTP/1.1 {status} Error\r\nContent-Length: 0\r\nRetry-After: 2\r\n\r\n");
            tcp.write_all(rejection.as_bytes()).await.unwrap();
            let frame = client.next().await.unwrap().unwrap();
            let error: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            assert_eq!(error["status"], outer);
            assert_eq!(error["error"]["upstream_status"], status);
            if outer == 502 {
                assert_eq!(error["headers"]["retry-after"], "2");
            } else {
                assert!(error.get("headers").is_none());
            }
        }
    })
    .await
    .unwrap();
    server.abort();
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn idle_websocket_answers_pings_and_reconnects_only_for_full_input() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::{
        net::TcpListener,
        time::{Duration, timeout},
    };
    use tokio_tungstenite::{accept_async, connect_async, tungstenite::Message};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.login("a", credential("a", u64::MAX)).unwrap();
    let (endpoint, server) = websocket_proxy(store, &listener).await;
    let (mut client, _) = connect_async(endpoint).await.unwrap();
    let full = json!({
        "type": "response.create", "model": "gpt-5.5", "input": "fixture",
        "service_tier": "future-tier"
    });
    let mut delta = full.clone();
    delta["previous_response_id"] = json!("resp_idle");

    timeout(Duration::from_secs(5), async {
        for attempt in 0..3 {
            client.send(Message::text(full.to_string())).await.unwrap();
            let (tcp, _) = listener.accept().await.unwrap();
            let mut upstream = accept_async(tcp).await.unwrap();
            let frame = upstream.next().await.unwrap().unwrap();
            let create: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            assert_eq!(create["service_tier"], "future-tier");
            assert!(create.get("previous_response_id").is_none());
            if attempt == 2 {
                // Losing the socket after a create must never replay that create.
                upstream.close(None).await.unwrap();
                let frame = client.next().await.unwrap().unwrap();
                let error: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                assert_eq!(error["status"], 400);
                assert_eq!(error["error"]["status"], 502);
                assert!(
                    error["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("closed")
                );
                break;
            }
            let completed = json!({
                "type": "response.completed", "response": {"id":"resp_idle","output":[]}
            });
            upstream
                .send(Message::text(completed.to_string()))
                .await
                .unwrap();
            loop {
                let frame = client.next().await.unwrap().unwrap();
                let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if event["type"] == "response.completed" {
                    break;
                }
            }
            upstream
                .send(Message::Ping(Bytes::from_static(b"idle")))
                .await
                .unwrap();
            assert_eq!(
                upstream.next().await.unwrap().unwrap(),
                Message::Pong(Bytes::from_static(b"idle"))
            );
            upstream.close(None).await.unwrap();
            // Wait until the proxy observes the close before starting another turn.
            assert!(matches!(upstream.next().await, Some(Ok(Message::Close(_)))));
            if attempt == 0 {
                client.send(Message::text(delta.to_string())).await.unwrap();
                let frame = client.next().await.unwrap().unwrap();
                let error: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                assert_eq!(error["error"]["code"], "previous_response_not_found");
            }
        }
    })
    .await
    .unwrap();
    server.abort();
}
