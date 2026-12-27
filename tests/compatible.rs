//! Disposable upstream and empty account registry. No live credentials.
use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use llm_proxy::{
    adapters::{
        inbound::http::router,
        outbound::{accounts::Store, openai_compatible::Client},
    },
    bootstrap::http_state,
    config::Config,
    ports::llm_provider::ProviderRegistry,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

struct Mock {
    app: Router,
    seen: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    _dir: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Mock {
    async fn new(replies: Vec<Response>) -> Self {
        Self::with_options(replies, "", "").await
    }
    async fn with_options(
        replies: Vec<Response>,
        first_options: &str,
        second_options: &str,
    ) -> Self {
        let seen = Arc::new(Mutex::new(vec![]));
        let captures = seen.clone();
        let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
        let handler = post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                captures.lock().unwrap().push((headers, body));
                queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| StatusCode::BAD_GATEWAY.into_response())
            },
        );
        let upstream = Router::new()
            .route("/reverse/v1/chat/completions", handler.clone())
            .route("/reverse/tokenize", handler);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let mut config = String::from(
            "default_provider='first'\n[providers.codex.models]\ngpt-test='gpt-test'\n",
        );
        for (id, model) in [("first", "large"), ("second", "small")] {
            let extra = if id == "first" {
                first_options
            } else {
                second_options
            };
            let path = dir.path().join(id);
            std::fs::write(&path, format!("mock-{id}\n")).unwrap();
            config.push_str(&format!(
                r#"
[providers.{id}]
type="openai_compatible"
base_url="http://{addr}/reverse/v1///"
api_key_file="{}"
[providers.{id}.models]
sonnet="{model}"
[providers.{id}.options]
structured_output=true
reasoning_content=true
parallel_tool_calls=true
{extra}
"#,
                path.display()
            ));
        }
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        let config = Config::load(dir.path()).unwrap();
        config.validate().unwrap();
        let mut providers = ProviderRegistry::default();
        for (id, settings) in config.providers.compatible.clone() {
            providers.register_instance(id, Arc::new(Client::new(settings).unwrap()));
        }
        let app = router(http_state(
            Store::open(dir.path()).unwrap(),
            config,
            providers,
        ));
        Self {
            app,
            seen,
            _dir: dir,
            server,
        }
    }
    async fn send(&self, path: &str, value: Value) -> (u16, String) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post(path)
                    .header("authorization", "Bearer inbound")
                    .header("content-type", "application/json")
                    .body(Body::from(value.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }
}
fn answer() -> Response {
    Json(json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":12,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":4},"completion_tokens_details":{"reasoning_tokens":3}}})).into_response()
}
fn sse(text: String) -> Response {
    let chunks = text
        .into_bytes()
        .into_iter()
        .map(|byte| Ok::<_, std::io::Error>(Bytes::from(vec![byte])));
    Body::from_stream(futures_util::stream::iter(chunks)).into_response()
}
fn calls() -> Response {
    let deltas = [
        json!({"role":"assistant"}),
        json!({}),
        json!({"reasoning_content":"é"}),
        json!({"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{"}},{"index":1,"id":"b","function":{"name":"read","arguments":"{\"x\":"}}]}),
        json!({"tool_calls":[{"index":1,"function":{"arguments":"2}"}},{"index":0,"function":{"arguments":"\"x\":1}"}}]}),
    ];
    let mut text = String::new();
    for delta in deltas {
        text.push_str(&format!(
            "data: {}\r\n\r\n",
            json!({"choices":[{"delta":delta}]})
        ));
    }
    text.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n");
    sse(text)
}
#[tokio::test]
#[ignore = "loopback"]
async fn messages_tools_roundtrip() {
    let mock = Mock::new(vec![calls(), answer()]).await;
    let mut request = json!({"model":"claude-sonnet-4","stream":true,"system":"guide","max_tokens":50,
        "tools":[{"name":"read","input_schema":{"type":"object"}}],
        "output_config":{"format":{"type":"json_schema","schema":{"type":"object"}}},
        "messages":[{"role":"user","content":"start"},{"role":"system","content":"later"},
            {"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}}]}]});
    let (status, text) = mock.send("/v1/messages", request.clone()).await;
    assert_eq!(status, 200, "{text}");
    for part in [
        "message_start",
        "thinking_delta",
        "é",
        "\"id\":\"a\"",
        "\"id\":\"b\"",
        "input_json_delta",
        "content_block_stop",
        "\"input_tokens\":10",
        "message_stop",
    ] {
        assert!(text.contains(part), "{text}");
    }
    request["stream"] = json!(false);
    request["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","content":[{"type":"tool_use","id":"a","name":"read","input":{"x":1}},{"type":"tool_use","id":"b","name":"read","input":{"x":2}}]}),
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"failed","is_error":true},{"type":"tool_result","tool_use_id":"b","content":[{"type":"tool_reference","tool_name":"read"}]}]})
    ]);
    let (status, text) = mock.send("/v1/messages", request).await;
    assert_eq!(status, 200, "{text}");
    let out: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(out["content"][0]["text"], "done");
    assert_eq!(out["usage"]["input_tokens"], 8);
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let (headers, body) = &seen[1];
    assert_eq!(headers["authorization"], "Bearer mock-first");
    assert_eq!(body["model"], "large");
    assert_eq!(body["messages"][0]["content"], "guide");
    assert_eq!(body["messages"][2]["content"], "later");
    assert_eq!(
        body["messages"][3]["content"][0]["image_url"]["url"],
        "data:image/png;base64,AA=="
    );
    assert_eq!(
        body["messages"][4]["tool_calls"][1]["function"]["arguments"],
        "{\"x\":2}"
    );
    assert!(
        body["messages"][5]["content"]
            .as_str()
            .unwrap()
            .contains("failed")
    );
    assert!(
        body["messages"][6]["content"]
            .as_str()
            .unwrap()
            .contains("tool_reference")
    );
    assert_eq!(body["messages"][6]["tool_call_id"], "b");
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["max_tokens"], 50);
}

#[tokio::test]
#[ignore = "loopback"]
async fn mixed_assistant_history_preserves_text_and_parallel_calls_in_json_and_sse() {
    let mock = Mock::new(vec![answer(), calls()]).await;
    let mut request = json!({
        "model": "sonnet",
        "messages": [
            {"role":"user", "content":"start"},
            {"role":"assistant", "content":[
                {"type":"text", "text":"First "},
                {"type":"tool_use", "name":"read", "id":"a", "input":{"x":1}},
                {"type":"text", "text":"and\n"},
                {"type":"tool_use", "name":"read", "id":"b", "input":{"x":2}},
                {"type":"text", "text":"last."}
            ]},
            {"role":"user", "content":[
                {"type":"tool_result", "tool_use_id":"b", "content":"second"},
                {"type":"tool_result", "tool_use_id":"a", "content":"first"},
                {"type":"text", "text":"continue"}
            ]}
        ]
    });
    for stream in [false, true] {
        request["stream"] = json!(stream);
        let (status, body) = mock.send("/v1/messages", request.clone()).await;
        assert_eq!(status, 200, "{body}");
        if stream {
            assert!(body.contains("message_stop"), "{body}");
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["content"][0]["text"],
                "done"
            );
        }
    }
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (_, body) in seen.iter() {
        assert_eq!(
            body["messages"],
            json!([
                {"role":"user", "content":"start"},
                {"role":"assistant", "content":"First and\nlast.", "tool_calls":[
                    {"id":"a", "type":"function", "function":{"name":"read","arguments":"{\"x\":1}"}},
                    {"id":"b", "type":"function", "function":{"name":"read","arguments":"{\"x\":2}"}}
                ]},
                {"role":"tool", "tool_call_id":"b", "content":"second"},
                {"role":"tool", "tool_call_id":"a", "content":"first"},
                {"role":"user", "content":"continue"}
            ])
        );
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn mixed_assistant_history_still_requires_matching_results_before_the_next_turn() {
    let mock = Mock::new(vec![]).await;
    let call = json!({"role":"assistant","content":[
        {"type":"tool_use","name":"read","id":"a","input":{}},
        {"type":"text","text":"waiting"}
    ]});
    let result = json!({"role":"user","content":[
        {"type":"tool_result","tool_use_id":"a","content":"ok"}
    ]});
    for messages in [
        json!([call]),
        json!([result]),
        json!([call, {"role":"assistant","content":"too soon"}, result]),
        json!([call, {"role":"user","content":"too soon"}, result]),
        json!([call, result, result]),
    ] {
        let request = json!({"model":"sonnet","messages":messages});
        assert_eq!(mock.send("/v1/messages", request).await.0, 400);
    }
    assert!(mock.seen.lock().unwrap().is_empty());
}

fn frames(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

#[tokio::test]
#[ignore = "loopback"]
async fn responses_tools_roundtrip() {
    let mock = Mock::new(vec![calls(), answer()]).await;
    let mut request = json!({
        "model":"small","stream":true,"instructions":"guide","include":["reasoning.encrypted_content"],
        "store":false,"service_tier":"priority","prompt_cache_key":"private",
        "tools":[{"type":"function","name":"read","parameters":{"type":"object"}}],
        "input":[{"role":"user","content":[{"type":"input_text","text":"start"}]},
            {"role":"developer","content":"later"},
            {"type":"reasoning","encrypted_content":"private"}]
    });
    let (status, text) = mock.send("/v1/responses", request.clone()).await;
    assert_eq!(status, 200, "{text}");
    let events = frames(&text);
    assert_eq!(events[0]["type"], "response.created");
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "response.function_call_arguments.delta")
    );
    let end = events.last().unwrap();
    assert_eq!(end["type"], "response.completed", "{text}");
    let items = end["response"]["output"].as_array().unwrap();
    assert_eq!(items[0]["type"], "reasoning");
    assert_eq!(items[1]["call_id"], "a");
    assert_eq!(items[2]["arguments"], "{\"x\":2}");
    request["stream"] = json!(false);
    let input = request["input"].as_array_mut().unwrap();
    input.extend(items.clone());
    for id in ["a", "b"] {
        input.push(json!({"type":"function_call_output","call_id":id,"output":"result"}));
    }
    let (status, text) = mock.send("/v1/responses", request).await;
    assert_eq!(status, 200, "{text}");
    let response: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(response["output"][0]["content"][0]["text"], "done");
    assert_eq!(response["usage"]["total_tokens"], 19);
    assert_eq!(
        response["usage"]["output_tokens_details"]["reasoning_tokens"],
        3
    );
    let seen = mock.seen.lock().unwrap();
    let (headers, body) = &seen[1];
    assert_eq!(headers["authorization"], "Bearer mock-second");
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["messages"][2]["role"], "system");
    assert_eq!(body["messages"][3]["tool_calls"][1]["id"], "b");
    assert_eq!(body["messages"][4]["tool_call_id"], "a");
    assert_eq!(
        body["messages"][5],
        json!({"role":"tool","tool_call_id":"b","content":"result"})
    );
    for field in [
        "private",
        "service_tier",
        "include",
        "store",
        "encrypted_content",
    ] {
        assert!(!body.to_string().contains(field));
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn responses_namespace_roundtrip_preserves_tool_identity() {
    let calls = json!([
        {"index":0,"id":"a","type":"function","function":{"name":"group__read","arguments":"{}"}},
        {"index":1,"id":"b","type":"function","function":{"name":"plain__read","arguments":"{}"}}
    ]);
    let start = json!({"choices":[{"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]});
    let buffered = json!({"choices":[{
        "message":{"tool_calls":calls},"finish_reason":"tool_calls"
    }]});
    let mock = Mock::new(vec![
        sse(format!("data: {start}\n\ndata: [DONE]\n\n")),
        Json(buffered).into_response(),
        answer(),
    ])
    .await;
    let mut request = json!({
        "model":"large","stream":true,
        "input":[{"role":"user","content":"start"}],
        "tools":[
            {"type":"namespace","name":"group","description":"group help","tools":[
                {"type":"function","name":"read","description":"read help","strict":false,
                 "parameters":{"type":"object","properties":{}}}
            ]},
            {"type":"function","name":"plain__read"}
        ]
    });
    let (status, text) = mock.send("/v1/responses", request.clone()).await;
    assert_eq!(status, 200);
    let events = frames(&text);
    let added = events
        .iter()
        .find(|e| e["type"] == "response.output_item.added")
        .unwrap();
    assert_eq!(added["item"]["namespace"], "group");
    assert_eq!(added["item"]["name"], "read");
    request["stream"] = json!(false);
    let (status, text) = mock.send("/v1/responses", request.clone()).await;
    assert_eq!(status, 200);
    let response: Value = serde_json::from_str(&text).unwrap();
    for output in [
        &events.last().unwrap()["response"]["output"],
        &response["output"],
    ] {
        assert_eq!(output[0]["namespace"], "group");
        assert_eq!(output[0]["name"], "read");
        assert_eq!(output[0]["call_id"], "a");
        assert!(output[1].get("namespace").is_none());
        assert_eq!(output[1]["name"], "plain__read");
    }
    let input = request["input"].as_array_mut().unwrap();
    input.extend(response["output"].as_array().unwrap().clone());
    for id in ["a", "b"] {
        input.push(json!({"type":"function_call_output","call_id":id,"output":"ok"}));
    }
    assert_eq!(mock.send("/v1/responses", request).await.0, 200);
    let seen = mock.seen.lock().unwrap();
    let body = &seen[2].1;
    assert_eq!(body["tools"][0]["function"]["name"], "group__read");
    assert_eq!(
        body["tools"][0]["function"]["description"],
        "group help\n\nread help"
    );
    assert_eq!(
        body["messages"][1]["tool_calls"][0]["function"]["name"],
        "group__read"
    );
    assert_eq!(body["messages"][2]["tool_call_id"], "a");
    assert_eq!(body["messages"][3]["tool_call_id"], "b");
}

#[tokio::test]
#[ignore = "loopback"]
async fn unsupported_semantics_never_dispatch() {
    let mock = Mock::new(vec![]).await;
    for extra in [
        json!({"tools":[{"type":"custom","name":"apply_patch"}]}),
        json!({"tools":[{"type":"namespace"}]}),
        json!({"tools":[{"type":"namespace","name":"files","tools":[{"type":"custom","name":"apply_patch"}]}]}),
        json!({"tools":[{"type":"namespace","name":"files","tools":[{"type":"function","name":"read"}]},
            {"type":"function","name":"files__read"}]}),
        json!({"tools":[{"type":"namespace","name":"files","tools":[{"type":"function","name":"read","strict":true}]}]}),
        json!({"input":[{"type":"function_call","namespace":"missing","name":"read","arguments":"{}","call_id":"c"},
            {"type":"function_call_output","call_id":"c","output":"result"}]}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"input":[{"type":"compaction"}]}),
        json!({"input":[{"type":"custom_tool_call","input":"patch"}]}),
        json!({"input":[{"type":"function_call","name":"apply_patch","arguments":"patch"}]}),
        json!({"previous_response_id":"resp_123"}),
        json!({"input":[{"type":"function_call_output","call_id":"c","output":"result"}]}),
    ] {
        let mut body = json!({"model":"large","input":"start"});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(mock.send("/v1/responses", body).await.0, 400);
    }
    assert!(mock.seen.lock().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "loopback"]
async fn status_isolated_single_dispatch() {
    let codes = [400, 401, 403, 404, 422, 429, 500, 503];
    let mock = Mock::new(
        codes
            .iter()
            .map(|code| (StatusCode::from_u16(*code).unwrap(), "private").into_response())
            .collect(),
    )
    .await;
    for code in codes {
        let (status, text) = mock
            .send(
                "/v1/responses",
                json!({"model":"small","input":"start","stream":true}),
            )
            .await;
        assert_eq!(status, code, "{text}");
        assert!(!text.contains("private"));
    }
    assert_eq!(mock.seen.lock().unwrap().len(), codes.len());
}

#[tokio::test]
#[ignore = "loopback"]
async fn single_system_message_preserves_instructions_and_tool_history() {
    let mock = Mock::with_options(
        vec![sse(text_frame() + "data: [DONE]\n\n"), answer()],
        "single_system_message=true",
        "single_system_message=true",
    )
    .await;
    let (status, body) = mock.send("/v1/messages", json!({
        "model":"large", "stream":true, "max_tokens":128000,
        "system":[{"type":"text","text":"first"}],
        "messages":[
            {"role":"user","content":"start"},
            {"role":"system","content":[{"type":"text","text":"second"},{"type":"text","text":"third"}]}
        ]
    })).await;
    assert_eq!(status, 200);
    assert!(body.contains("message_stop"), "{body}");
    let (status, _) = mock
        .send(
            "/v1/responses",
            json!({
                "model":"small",
                "input":[
                    {"role":"user","content":"start"},
                    {"role":"developer","content":"second"},
                    {"type":"function_call","name":"read","call_id":"a","arguments":"{}"},
                    {"type":"function_call_output","call_id":"a","output":"result"},
                    {"role":"system","content":"third"}
                ]
            }),
        )
        .await;
    assert_eq!(status, 200);
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].1["max_tokens"], 128000);
    assert_eq!(
        seen[0].1["messages"],
        json!([
            {"role":"system","content":"first\n\nsecond\n\nthird"},
            {"role":"user","content":"start"}
        ])
    );
    let messages = seen[1].1["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(
        messages[0],
        json!({"role":"system","content":"second\n\nthird"})
    );
    assert_eq!(messages[1], json!({"role":"user","content":"start"}));
    assert_eq!(messages[2]["tool_calls"][0]["id"], "a");
    assert_eq!(
        messages[3],
        json!({"role":"tool","tool_call_id":"a","content":"result"})
    );
}

#[tokio::test]
#[ignore = "loopback"]
async fn effort_mapping_uses_resolved_model_and_only_explicit_effort() {
    let mock = Mock::with_options(
        vec![answer(), answer(), answer(), answer(), answer(), answer()],
        "reasoning_effort=true\neffort_map.large={medium='high'}",
        "reasoning_effort=true",
    )
    .await;
    for (path, request) in [
        (
            "/v1/messages",
            json!({
                "model":"claude-sonnet-4", "output_config":{"effort":"medium"},
                "thinking":{"type":"adaptive"}, "messages":[{"role":"user","content":"hi"}]
            }),
        ),
        (
            "/v1/responses",
            json!({"model":"large","input":"hi","reasoning":{"effort":"medium"}}),
        ),
        (
            "/v1/responses",
            json!({"model":"small","input":"hi","reasoning":{"effort":"medium"}}),
        ),
        (
            "/v1/responses",
            json!({"model":"large","input":"hi","reasoning":{"effort":"low"}}),
        ),
        (
            "/v1/messages",
            json!({
                "model":"large", "thinking":{"type":"adaptive"}, "messages":[{"role":"user","content":"hi"}]
            }),
        ),
        (
            "/v1/responses",
            json!({"model":"large","input":"hi","reasoning":{"effort":"none"}}),
        ),
    ] {
        let (status, text) = mock.send(path, request).await;
        assert_eq!(status, 200, "{text}");
    }
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 6);
    assert_eq!(seen[0].1["reasoning_effort"], "high");
    assert_eq!(seen[1].1["reasoning_effort"], "high");
    assert_eq!(seen[2].1["reasoning_effort"], "medium");
    assert_eq!(seen[3].1["reasoning_effort"], "low");
    assert!(seen[4].1.get("reasoning_effort").is_none());
    assert_eq!(seen[5].1["reasoning_effort"], "none");
    for (_, body) in seen.iter() {
        assert!(body.get("thinking").is_none());
        assert!(body.get("reasoning").is_none());
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn effort_disabled_and_reasoning_only_length_is_incomplete() {
    let frame = json!({
        "choices":[{"delta":{"reasoning":"private"},"finish_reason":"length"}],
        "usage":{"prompt_tokens":8,"completion_tokens":5,
            "completion_tokens_details":{"reasoning_tokens":5}}
    });
    let mock = Mock::new(vec![sse(format!("data: {frame}\n\ndata: [DONE]\n\n"))]).await;
    let (status, body) = mock
        .send(
            "/v1/responses",
            json!({
                "model":"large","input":"hi","stream":true,"reasoning":{"effort":"medium"}
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert!(!body.contains("private"));
    let events = frames(&body);
    let end = events.last().unwrap();
    assert_eq!(end["type"], "response.incomplete");
    assert_eq!(end["response"]["usage"]["output_tokens"], 5);
    assert_eq!(
        end["response"]["usage"]["output_tokens_details"]["reasoning_tokens"],
        5
    );
    let seen = mock.seen.lock().unwrap();
    assert!(seen[0].1.get("reasoning_effort").is_none());
}

#[tokio::test]
#[ignore = "loopback"]
async fn chat_stream_validation_errors_are_terminal() {
    let mock = Mock::new(vec![sse(
        "data: {\"error\":{\"code\":400,\"message\":\"private\"}}\n\ndata: [DONE]\n\n".into(),
    )])
    .await;
    let (status, body) = mock
        .send(
            "/v1/messages",
            json!({
                "model":"large","stream":true,"messages":[{"role":"user","content":"hi"}]
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert!(body.contains("invalid_request_error"), "{body}");
    assert!(!body.contains("message_stop"));
    assert!(!body.contains("private"));
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "loopback"]
async fn responses_only_remaps_recognized_system_position_rejections() {
    let cases = [
        ("System message must be at the beginning", 400),
        ("private unrecognized rejection", 422),
    ];
    let mock = Mock::new(
        cases
            .iter()
            .map(|(message, _)| {
                let body = Json(json!({"error": {"message": message}}));
                (StatusCode::UNPROCESSABLE_ENTITY, body).into_response()
            })
            .collect(),
    )
    .await;
    for (_, expected) in cases {
        let (status, text) = mock
            .send(
                "/v1/responses",
                json!({"model": "small", "input": "start", "stream": true}),
            )
            .await;
        assert_eq!(status, expected, "{text}");
        assert!(!text.contains("private"));
        if expected == 400 {
            let body: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(body["error"]["code"], "system_message_position");
            assert_eq!(body["error"]["type"], "invalid_request_error");
        }
    }
    assert_eq!(mock.seen.lock().unwrap().len(), cases.len());
}

#[tokio::test]
#[ignore = "loopback"]
async fn system_position_error_is_actionable_and_never_replayed() {
    let error = json!({"detail":{
        "message":"private", "reason":"System message must be at the beginning."
    }});
    let mock = Mock::new(vec![
        (StatusCode::UNPROCESSABLE_ENTITY, Json(error)).into_response(),
    ])
    .await;
    let (status, text) = mock
        .send(
            "/v1/messages",
            json!({
                "model":"large","max_tokens":64,
                "messages":[{"role":"user","content":"start"},{"role":"system","content":"later"}]
            }),
        )
        .await;
    assert_eq!(status, 422);
    assert!(text.contains("single_system_message"), "{text}");
    assert!(!text.contains("private"));
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
}

fn text_frame() -> String {
    format!(
        "data: {}\n\n",
        json!({"choices":[{"delta":{"content":"héllo"},"finish_reason":"stop"}]})
    )
}

#[tokio::test]
#[ignore = "loopback"]
async fn stream_requires_finish_and_done() {
    let mock = Mock::new(vec![
        sse(text_frame()),
        sse("data: [DONE]\n\n".into()),
        sse("data: {\n\n".into()),
        sse("data: {\"error\":{\"message\":\"private\"}}\n\n".into()),
        sse(text_frame() + "data: [DONE]\n\n"),
    ])
    .await;
    for i in 0..5 {
        let (status, text) = mock
            .send(
                "/v1/responses",
                json!({"model":"large","stream":true,"input":"hello"}),
            )
            .await;
        assert_eq!(status, 200);
        assert!(!text.contains("private"));
        assert_eq!(text.contains("response.completed"), i == 4, "{text}");
        if i == 4 {
            assert!(text.contains("héllo"));
        } else {
            assert!(text.contains("response.failed"), "{text}");
        }
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn socket_full_creates_use_http_and_reject_continuation() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let mock = Mock::new(vec![sse(text_frame() + "data: [DONE]\n\n")]).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mock.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut ws, _) = connect_async(format!("ws://{addr}/v1/responses"))
        .await
        .unwrap();
    let mut request = json!({"type":"response.create","model":"small","input":"hi"});
    for continuation in [false, true] {
        if continuation {
            request["previous_response_id"] = json!("resp_123");
        }
        ws.send(Message::Text(request.to_string().into()))
            .await
            .unwrap();
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
            if continuation {
                assert_eq!(frame["error"]["code"], "unsupported_feature");
                break;
            }
            assert_ne!(frame["type"], "error", "{frame}");
            if frame["type"] == "response.completed" {
                assert_eq!(
                    frame["response"]["output"][0]["content"][0]["text"],
                    "héllo"
                );
                break;
            }
        }
    }
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
#[ignore = "loopback"]
async fn dropping_downstream_cancels_idle_upstream() {
    let (closed, observed) = tokio::sync::oneshot::channel::<()>();
    let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
        let _keep = &closed;
        std::task::Poll::<Option<Result<Bytes, std::io::Error>>>::Pending
    }));
    let mock = Mock::new(vec![body.into_response()]).await;
    let response = mock
        .app
        .clone()
        .oneshot(
            Request::post("/v1/responses")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"large","input":"hi","stream":true}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    drop(response);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), observed)
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "loopback"]
async fn forced_tool_with_stop_is_tool_use_in_json_and_sse() {
    let buffered = Json(json!({"choices":[{
        "message":{"tool_calls":[{"id":"a","type":"function",
            "function":{"name":"read","arguments":"{\"x\":1}"}}]},
        "finish_reason":"stop"
    }]}))
    .into_response();
    let stream = [
        json!({"delta":{"tool_calls":[{"index":0,"id":"a","type":"function",
            "function":{"name":"read","arguments":"{\"x\":"}}]}}),
        json!({"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}}),
        json!({"delta":{},"finish_reason":"stop"}),
    ]
    .into_iter()
    .map(|choice| format!("data: {}\n\n", json!({"choices":[choice]})))
    .collect::<String>();
    let mock = Mock::new(vec![buffered, sse(stream + "data: [DONE]\n\n")]).await;
    let mut request = json!({
        "model":"large","max_tokens":128,"messages":[{"role":"user","content":"start"}],
        "tools":[{"name":"read","input_schema":{"type":"object"}}],
        "tool_choice":{"type":"tool","name":"read"}
    });
    let (status, body) = mock.send("/v1/messages", request.clone()).await;
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["stop_reason"], "tool_use");
    assert_eq!(
        value["content"][0],
        json!({"type":"tool_use","id":"a","name":"read","input":{"x":1}})
    );

    request["stream"] = json!(true);
    let (status, body) = mock.send("/v1/messages", request).await;
    assert_eq!(status, 200);
    let mut events = frames(&body);
    events.retain(|event| event["type"] != "ping");
    assert_eq!(
        events
            .iter()
            .map(|e| e["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    assert_eq!(
        events[1]["content_block"],
        json!({"type":"tool_use","id":"a","name":"read","input":{}})
    );
    let args: String = events
        .iter()
        .filter_map(|e| e["delta"]["partial_json"].as_str())
        .collect();
    assert_eq!(args, r#"{"x":1}"#);
    assert_eq!(events[5]["delta"]["stop_reason"], "tool_use");
    assert_eq!(mock.seen.lock().unwrap().len(), 2);
}

#[tokio::test]
#[ignore = "loopback"]
async fn stop_does_not_complete_invalid_or_truncated_calls() {
    let mut replies = Vec::new();
    for (reason, id, args) in [
        ("stop", "a", "{}"),
        ("stop", "a", "{"),
        ("stop", "", "{}"),
        ("length", "a", "{}"),
        ("content_filter", "a", "{}"),
    ] {
        let call = json!({"id":id,"function":{"name":"read","arguments":args}});
        let reply = json!({"choices":[{"message":{"tool_calls":[call]},"finish_reason":reason}]});
        replies.push(Json(reply).into_response());
    }
    let mock = Mock::new(replies).await;
    for expected in [200, 502, 502, 502, 502] {
        let (status, body) = mock
            .send("/v1/responses", json!({"model":"large","input":"hi"}))
            .await;
        assert_eq!(status, expected, "{body}");
        if expected == 200 {
            let value: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(value["output"][0]["type"], "function_call");
            assert_eq!(value["output"][0]["call_id"], "a");
        }
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn buffered_finish_reasons_and_bad_calls() {
    let mut replies = Vec::new();
    for (reason, message) in [
        ("length", json!({"content":"part"})),
        ("content_filter", json!({"content":null})),
        ("stop", json!({"refusal":"declined"})),
        (
            "tool_calls",
            json!({"tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
        ),
        (
            "tool_calls",
            json!({"tool_calls":[{"id":"a","function":{"name":"read","arguments":"{"}}]}),
        ),
        ("unknown", json!({"content":"invalid"})),
    ] {
        replies.push(
            Json(json!({"choices":[{"message":message,"finish_reason":reason}]})).into_response(),
        );
    }
    let mock = Mock::new(replies).await;
    for i in 0..6 {
        let (status, text) = mock
            .send("/v1/responses", json!({"model":"large","input":"hi"}))
            .await;
        let value: Value = serde_json::from_str(&text).unwrap();
        match i {
            0 | 1 => {
                assert_eq!(value["status"], "incomplete");
                assert_eq!(
                    value["incomplete_details"]["reason"],
                    if i == 0 {
                        "max_output_tokens"
                    } else {
                        "content_filter"
                    }
                );
            }
            2 => assert_eq!(value["output"][0]["content"][0]["type"], "refusal"),
            3 => assert_eq!(value["output"][0]["call_id"], "a"),
            _ => assert_eq!(status, 502),
        }
    }
}

#[test]
fn invalid_settings_and_missing_key() {
    let base = "[providers.test]\ntype='openai_compatible'\nbase_url='https://example.test/path'\n";
    for extra in [
        "",
        "api_key_file='relative'",
        "api_key_env='KEY'\napi_key_file='/tmp/key'",
        "api_key='literal'",
        "wire_api='responses'",
        "api_key_env='KEY'\noptions.image_history.old_scale=0.0",
        "api_key_env='KEY'\noptions.image_history.medium_scale=1.1",
        "api_key_env='KEY'\noptions.image_history.old_scale=0.8",
        "api_key_env='KEY'\n[providers.test.options]\nunknown=true",
        "api_key_env='KEY'\nmodels.a='large'\noptions.effort_map.large.medium='high'",
        "api_key_env='KEY'\nmodels.a='large'\noptions.reasoning_effort=true\noptions.effort_map.a.medium='high'",
        "api_key_env='KEY'\nmodels.a='large'\noptions.reasoning_effort=true\noptions.effort_map.large.medium='unknown'",
    ] {
        assert!(
            !toml::from_str::<Config>(&format!("{base}{extra}"))
                .is_ok_and(|c| c.validate().is_ok())
        );
    }
    let config: Config = toml::from_str(&format!(
        "{base}api_key_env='LLM_PROXY_UNSET_{}'",
        uuid::Uuid::new_v4().simple()
    ))
    .unwrap();
    config.validate().unwrap();
    assert!(Client::new(config.providers.compatible["test"].clone()).is_err());
}

#[tokio::test]
#[ignore = "loopback"]
async fn model_catalog_and_client_token_limits() {
    let mock = Mock::new(vec![answer(), answer()]).await;
    let response = mock
        .app
        .clone()
        .oneshot(Request::get("/v1/models").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    let item = value["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "small")
        .unwrap();
    assert!(item.get("context_window").is_none());
    assert!(item.get("max_output_tokens").is_none());
    for max in [56, 200] {
        let (status, _) = mock
            .send(
                "/v1/responses",
                json!({"model":"small","input":"hi","max_output_tokens":max}),
            )
            .await;
        assert_eq!(status, 200);
    }
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen[0].1["max_tokens"], 56);
    assert_eq!(seen[1].1["max_tokens"], 200);
}

#[tokio::test]
#[ignore = "loopback"]
async fn tool_images_follow_all_parallel_results_before_user_text() {
    let mock = Mock::new(vec![answer(), answer()]).await;
    let image = |mime: &str, data: &str| {
        json!({
            "type": "image",
            "source": {"type": "base64", "media_type": mime, "data": data}
        })
    };
    let first = json!({
        "type": "tool_result", "tool_use_id": "b", "is_error": true,
        "content": [
            {"type": "text", "text": "before"},
            image("image/jpeg", "AA=="),
            {"type": "text", "text": "after"},
            image("image/webp", "AQ==")
        ]
    });
    let second = json!({
        "type": "tool_result", "tool_use_id": "a",
        "content": [image("image/png", "Ag==")]
    });
    let followup = json!({"type": "text", "text": "Compare."});
    let mut request = json!({
        "model": "claude-sonnet-4",
        "messages": [
            {"role": "user", "content": "start"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "a", "name": "Read", "input": {}},
                {"type": "tool_use", "id": "b", "name": "mcp__capture", "input": {}}
            ]},
            {"role": "user", "content": [first, second, followup]}
        ]
    });
    let (status, body) = mock.send("/v1/messages", request.clone()).await;
    assert_eq!(status, 200, "{body}");
    request["messages"][2]["content"] = json!([first]);
    request["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role": "user", "content": [second, followup]}));
    let (status, body) = mock.send("/v1/messages", request.clone()).await;
    assert_eq!(status, 200, "{body}");
    request["messages"].as_array_mut().unwrap().pop();
    assert_eq!(mock.send("/v1/messages", request).await.0, 400);

    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].1["messages"], seen[1].1["messages"]);
    let messages = seen[0].1["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);
    assert_eq!(
        messages[2],
        json!({
            "role": "tool", "tool_call_id": "b",
            "content": "Tool execution failed:\nbefore\n[Tool image 1]\nafter\n[Tool image 2]"
        })
    );
    assert_eq!(
        messages[3],
        json!({"role": "tool", "tool_call_id": "a", "content": "[Tool image 3]"})
    );
    assert_eq!(
        messages[4],
        json!({"role": "user", "content": [
            {"type": "text", "text": "[Tool image 1]"},
            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AA=="}},
            {"type": "text", "text": "[Tool image 2]"},
            {"type": "image_url", "image_url": {"url": "data:image/webp;base64,AQ=="}},
            {"type": "text", "text": "[Tool image 3]"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,Ag=="}},
            followup
        ]})
    );
}

#[tokio::test]
#[ignore = "loopback"]
async fn messages_preserve_sampling_stops_and_mcp_declarations() {
    let mock = Mock::new(vec![answer(), answer()]).await;
    let schema = json!({
        "type": "object",
        "properties": {"query": {"type": "string"}},
        "required": ["query"],
        "additionalProperties": false
    });
    let request = json!({
        "model": "large",
        "system": [{"type": "text", "text": "policy"}, {"type": "text", "text": "project"}],
        "messages": [{"role": "user", "content": "start"}],
        "temperature": 0,
        "top_p": 0.75,
        "stop_sequences": ["\nEND", "xong"],
        "tool_choice": {
            "type": "tool",
            "name": "mcp__local__lookup",
            "disable_parallel_tool_use": true
        },
        "tools": [{
            "name": "mcp__local__lookup",
            "description": "Find local entries",
            "input_schema": schema
        }]
    });
    let (status, text) = mock.send("/v1/messages", request).await;
    assert_eq!(status, 200, "{text}");
    let minimal = json!({"model": "large", "messages": [{"role": "user", "content": "start"}]});
    let (status, text) = mock.send("/v1/messages", minimal.clone()).await;
    assert_eq!(status, 200, "{text}");
    for (key, value) in [
        ("temperature", json!(-0.1)),
        ("top_p", json!(1.1)),
        ("top_k", json!(10)),
        ("stop_sequences", json!([""])),
        ("stop_sequences", json!(["a", "b", "c", "d", "e"])),
        ("stop_sequences", json!(["a", 2])),
    ] {
        let mut invalid = minimal.clone();
        invalid[key] = value;
        let (status, text) = mock.send("/v1/messages", invalid).await;
        assert_eq!(status, 400, "{key}: {text}");
    }
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let body = &seen[0].1;
    assert_eq!(body["messages"][0]["content"], "policy\n\nproject");
    assert_eq!(body["temperature"], 0.0);
    assert_eq!(body["top_p"], 0.75);
    assert_eq!(body["stop"], json!(["\nEND", "xong"]));
    assert_eq!(
        body["tool_choice"]["function"]["name"],
        "mcp__local__lookup"
    );
    assert_eq!(body["parallel_tool_calls"], false);
    assert_eq!(
        body["tools"][0]["function"],
        json!({
            "name": "mcp__local__lookup",
            "description": "Find local entries",
            "parameters": schema
        })
    );
    for key in ["temperature", "top_p", "stop"] {
        assert!(seen[1].1.get(key).is_none());
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn optional_tokenizer_counts_translated_chat_and_distinguishes_bad_replies() {
    let mock = Mock::with_options(
        vec![
            Json(json!({"count":789,"tokens":[1,2]})).into_response(),
            answer(),
            StatusCode::NOT_FOUND.into_response(),
            Json(json!({"count":"invalid"})).into_response(),
            StatusCode::UNAUTHORIZED.into_response(),
        ],
        "vllm_tokenize=true",
        "",
    )
    .await;
    let payload = json!({
        "model":"sonnet","system":"guide","max_tokens":32,
        "tools":[{"name":"mcp__demo","input_schema":{"type":"object"}}],
        "messages":[{"role":"user","content":"hello"}]
    });
    let path = "/v1/messages/count_tokens";
    let (status, result) = mock.send(path, payload.clone()).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!({"input_tokens":789})
    );
    assert_eq!(mock.send("/v1/messages", payload.clone()).await.0, 200);
    let (status, fallback) = mock.send(path, payload.clone()).await;
    assert_eq!(status, 200);
    assert_ne!(fallback, result);
    assert_eq!(mock.send(path, payload.clone()).await.0, 502);
    assert_eq!(mock.send(path, payload.clone()).await.0, 401);
    let local = Mock::new(vec![]).await;
    assert_eq!(local.send(path, payload).await, (200, fallback));
    assert!(local.seen.lock().unwrap().is_empty());
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[0].0["authorization"], "Bearer mock-first");
    assert_eq!(seen[0].1["model"], "large");
    for field in ["messages", "tools"] {
        assert_eq!(seen[0].1[field], seen[1].1[field]);
    }
    for field in ["stream", "max_tokens", "tool_choice"] {
        assert!(seen[0].1.get(field).is_none());
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn messages_request_stream_usage_by_default_and_accept_explicit_opt_out() {
    for (option, enabled) in [("", true), ("stream_usage=false", false)] {
        let mut stream = text_frame();
        if enabled {
            let usage = json!({"choices":[], "usage":{
                "prompt_tokens": 101, "completion_tokens": 8, "total_tokens": 109,
                "prompt_tokens_details":{"cached_tokens":50},
                "completion_tokens_details":{"reasoning_tokens":4}
            }});
            stream.push_str(&format!("data: {usage}\n\n"));
        }
        stream.push_str("data: [DONE]\n\n");
        let mock = Mock::with_options(vec![sse(stream)], option, "").await;
        let (status, text) = mock
            .send(
                "/v1/messages",
                json!({
                    "model":"sonnet","stream":true,"messages":[{"role":"user","content":"test"}]
                }),
            )
            .await;
        assert_eq!(status, 200, "{text}");
        let delta = frames(&text)
            .into_iter()
            .find(|frame| frame["type"] == "message_delta")
            .unwrap();
        let usage = &delta["usage"];
        let seen = mock.seen.lock().unwrap();
        let request = &seen[0].1;
        if enabled {
            assert_eq!(request["stream_options"]["include_usage"], true);
            assert_eq!(usage["input_tokens"], 51);
            assert_eq!(usage["cache_read_input_tokens"], 50);
            assert_eq!(usage["output_tokens"], 8);
            assert_eq!(usage["output_tokens_details"]["reasoning_tokens"], 4);
        } else {
            assert!(request.get("stream_options").is_none());
            assert_eq!(usage["output_tokens"], 2);
        }
    }
}

fn screenshot(format: image::ImageFormat, width: u32, height: u32) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height)
        .write_to(&mut buffer, format)
        .unwrap();
    json!({"type":"image", "source":{
        "type":"base64", "media_type":format.to_mime_type(), "data":STANDARD.encode(buffer.into_inner())
    }})
}

#[tokio::test]
#[ignore = "loopback"]
async fn image_history_tiers_span_results_preserve_direct_images_and_match_preflight() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{GenericImageView, ImageFormat};
    let mock = Mock::with_options(
        vec![answer(), Json(json!({"count":42})).into_response()],
        "vllm_tokenize=true\nimage_history.enabled=true",
        "",
    )
    .await;
    let png = screenshot(ImageFormat::Png, 40, 80);
    let jpeg = screenshot(ImageFormat::Jpeg, 40, 80);
    let mut messages = vec![json!({"role":"user","content":[png]})];
    for id in ["one", "two"] {
        messages.push(json!({"role":"assistant","content":[
            {"type":"tool_use","id":id,"name":"Read","input":{}}
        ]}));
        messages.push(json!({"role":"user","content":[
            {"type":"tool_result","tool_use_id":id,"content":[png,jpeg,png,jpeg,png,jpeg]}
        ]}));
    }
    messages.push(json!({"role":"user","content":[jpeg]}));
    let payload = json!({"model":"sonnet","messages":messages});
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        let (status, body) = mock.send(path, payload.clone()).await;
        assert_eq!(status, 200, "{body}");
    }
    let seen = mock.seen.lock().unwrap();
    let messages = &seen[0].1["messages"];
    assert_eq!(messages, &seen[1].1["messages"]);
    let urls: Vec<_> = messages
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter_map(|p| p["image_url"]["url"].as_str())
        .collect();
    assert_eq!(urls.len(), 14);
    for (i, url) in urls.iter().enumerate() {
        let (prefix, encoded) = url.split_once(',').unwrap();
        let original = if i == 0 || (i < 13 && i % 2 == 1) {
            &png
        } else {
            &jpeg
        };
        assert_eq!(
            prefix,
            format!(
                "data:{};base64",
                original["source"]["media_type"].as_str().unwrap()
            )
        );
        match i {
            1..=9 => {
                let bytes = STANDARD.decode(encoded).unwrap();
                let dimensions = image::load_from_memory(&bytes).unwrap().dimensions();
                assert_eq!(dimensions, if i <= 2 { (10, 20) } else { (20, 40) });
            }
            _ => assert_eq!(original["source"]["data"], encoded),
        }
    }
}

#[tokio::test]
#[ignore = "loopback"]
async fn image_history_custom_scale_and_decode_limits_apply_before_dispatch() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{GenericImageView, ImageFormat};
    let mock = Mock::with_options(
        vec![answer()],
        "image_history={enabled=true,keep_original=0,medium_count=0,old_scale=0.3}",
        "",
    )
    .await;
    let request = |image: Value| {
        json!({"model":"sonnet","messages":[
            {"role":"assistant","content":[{"type":"tool_use","id":"a","name":"Read","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":[image]}]}
        ]})
    };
    let mut bad = screenshot(ImageFormat::Png, 40, 80);
    bad["source"]["data"] = json!("invalid-private");
    for image in [bad, screenshot(ImageFormat::Png, 8193, 1)] {
        let (status, body) = mock.send("/v1/messages", request(image)).await;
        assert_eq!(status, 400);
        assert!(!body.contains("invalid-private"));
    }
    let payload = request(screenshot(ImageFormat::Png, 40, 80));
    assert_eq!(mock.send("/v1/messages", payload).await.0, 200);
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let url = seen[0].1["messages"][2]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap();
    let decoded = STANDARD.decode(url.split_once(',').unwrap().1).unwrap();
    assert_eq!(
        image::load_from_memory(&decoded).unwrap().dimensions(),
        (12, 24)
    );
}
