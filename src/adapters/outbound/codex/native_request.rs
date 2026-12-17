//! Prepare validated native input by rewriting only gateway-owned fields.
use super::reasoning::ReasoningSigner;
use crate::{
    domain::{GenerationRequest, NativeRequest, error::ProxyError},
    ports::request_routing::{RequestRoute, RouteOptions},
};
use serde_json::{Map, Value, json};

pub(super) fn validate(
    request: &GenerationRequest,
    route: &RequestRoute,
) -> Result<(), ProxyError> {
    let Some(native) = &request.transcript else {
        return Ok(());
    };
    let RouteOptions::Codex(options) = &route.options else {
        return Err(ProxyError::invalid("Responses requires a Codex route"));
    };
    tools_to_lift(native, options.responses_lite)?;
    if native.uses_hosted_web_search && !options.native_web_search {
        return Err(
            ProxyError::invalid("Hosted web search is disabled for this model route")
                .with_code("unsupported_model_capability"),
        );
    }
    if request.max_output_tokens.is_some() {
        return Err(
            ProxyError::invalid("The Codex backend does not support max_output_tokens")
                .with_code("unsupported_parameter"),
        );
    }
    if let Some(tier) = native
        .body
        .get("service_tier")
        .filter(|tier| !tier.is_null())
        && options
            .service_tier
            .is_none_or(|configured| tier.as_str() != Some(configured.as_str()))
    {
        return Err(ProxyError::invalid(
            "Requested service_tier does not match the configured model route",
        )
        .with_code("service_tier_route_conflict"));
    }
    Ok(())
}

/// Only a single leading developer catalog is equivalent to full Responses tools.
/// Moving a later batch to the front would change when its tools become available.
fn tools_to_lift(native: &NativeRequest, lite: bool) -> Result<Option<&Value>, ProxyError> {
    let first = native.body.get("input").and_then(|input| input.get(0));
    match (lite, native.additional_tool_batches, first) {
        (false, 0, _) | (true, 1.., _) => Ok(None),
        (true, 0, _) => Err(
            ProxyError::invalid("Responses Lite requires additional_tools input")
                .with_code("unsupported_model_capability"),
        ),
        (false, 1, Some(item)) if item["type"] == "additional_tools" => Ok(Some(&item["tools"])),
        (false, _, _) => Err(ProxyError::invalid(
            "Full Responses requires one leading additional_tools batch",
        )
        .with_code("unsupported_model_capability")),
    }
}

pub(super) fn prepare(
    request: &GenerationRequest,
    route: &RequestRoute,
    account: &str,
    generation: &str,
    signer: &ReasoningSigner,
    session: Option<&str>,
) -> Result<Value, ProxyError> {
    let native = request
        .transcript
        .as_ref()
        .ok_or_else(|| ProxyError::protocol("Missing native request"))?;
    let RouteOptions::Codex(options) = &route.options else {
        return Err(ProxyError::invalid("Responses requires a Codex route"));
    };
    let lifted_tools = tools_to_lift(native, options.responses_lite)?;
    let Some(input) = native.body.get("input") else {
        return Err(ProxyError::protocol("Missing validated native input"));
    };
    let input = match input {
        Value::String(text) => vec![json!({
            "type":"message", "role":"user", "content":[{"type":"input_text", "text":text}]
        })],
        Value::Array(items) => items
            .iter()
            .skip(usize::from(lifted_tools.is_some()))
            .map(|item| prepare_item(item, account, generation, &route.model, signer))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(ProxyError::protocol("Invalid validated native input")),
    };
    let mut body: Map<_, _> = native
        .body
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "input"
                    | "client_metadata"
                    | "service_tier"
                    | "model"
                    | "stream"
                    | "store"
                    | "max_output_tokens"
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    body.insert("input".into(), Value::Array(input));
    body.insert("model".into(), json!(route.model));
    body.insert("stream".into(), Value::Bool(true));
    body.insert("store".into(), Value::Bool(false));
    if body.get("prompt_cache_key").is_none_or(Value::is_null)
        && let Some(session) = session
    {
        body.insert("prompt_cache_key".into(), json!(session));
    }
    if let Some(tools) = lifted_tools {
        body.insert("tools".into(), tools.clone());
    } else if options.responses_lite {
        // Ingress accepts tools:null as absent, but Lite uses only in-band declarations.
        body.remove("tools");
    }
    if let Some(tier) = options.service_tier {
        body.insert("service_tier".into(), json!(tier.as_str()));
    }
    Ok(Value::Object(body))
}

fn prepare_item(
    item: &Value,
    account: &str,
    generation: &str,
    model: &str,
    signer: &ReasoningSigner,
) -> Result<Value, ProxyError> {
    let kind = item
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("message");
    if kind == "reasoning"
        && let Some(signature) = item.get("encrypted_content").and_then(Value::as_str)
    {
        let replay = signer.verify(signature, account, generation, model)
            .filter(|replay| Some(replay.id.as_str()) == item.get("id").and_then(Value::as_str))
            .ok_or_else(|| ProxyError::invalid("Reasoning state does not belong to the selected model and login; resend without encrypted reasoning")
                .with_code("incompatible_reasoning_state"))?;
        let mut wire = item
            .as_object()
            .ok_or_else(|| ProxyError::protocol("Invalid validated reasoning item"))?
            .iter()
            .filter(|(key, _)| key.as_str() != "encrypted_content")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<Map<_, _>>();
        wire.insert(
            "encrypted_content".into(),
            Value::String(replay.encrypted_content),
        );
        return Ok(Value::Object(wire));
    }
    let mut wire = item.clone();
    if kind == "message" {
        // The public shorthand accepts string content; the pinned backend wire uses parts.
        if let Some(text) = item.get("content").and_then(Value::as_str) {
            wire["content"] = if item["role"] == "assistant" {
                json!([{"type":"output_text", "text":text, "annotations":[]}])
            } else {
                json!([{"type":"input_text", "text":text}])
            };
        }
        if item.get("type").is_none() {
            wire["type"] = json!("message");
        }
    }
    Ok(wire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adapters::inbound::http::responses::Responses, config::Config,
        ports::protocol_adapter::ProtocolAdapter,
    };

    fn request(value: Value) -> GenerationRequest {
        Responses.decode(value).unwrap()
    }

    #[test]
    fn preserves_wire_shape_except_gateway_owned_fields() {
        let value = json!({
            "model":"gpt-5.5", "stream":false, "client_metadata":{"path":"private-fixture"},
            "instructions":"fixture", "input":[
                {"type":"message","role":"assistant","phase":"commentary","status":"completed",
                 "content":[{"type":"output_text","text":"hello","annotations":[]}]}
            ],
            "tools":[{"type":"custom","name":"patch","format":{"type":"text"}}],
            "tool_choice":"auto", "parallel_tool_calls":false,
            "text":{"format":{"type":"text"}}, "include":[]
        });
        let request = request(value.clone());
        let route = Config::default().resolve_route("gpt-5.5", None).unwrap();
        let actual = prepare(
            &request,
            &route,
            "a",
            "generation",
            &ReasoningSigner::new([0; 32]),
            Some("thread"),
        )
        .unwrap();
        let mut expected = value;
        expected.as_object_mut().unwrap().remove("client_metadata");
        expected["stream"] = Value::Bool(true);
        expected["store"] = Value::Bool(false);
        expected["prompt_cache_key"] = json!("thread");
        assert_eq!(actual, expected);
    }

    #[test]
    fn normalized_tools_prefix_keeps_full_route_and_search_admission() {
        let tools = json!([
            {"type":"namespace", "name":"functions", "description":"", "tools":[
                {"type":"custom", "name":"exec", "format":{"type":"text"}}
            ]},
            {"type":"namespace", "name":"functions", "description":"Discovered tools", "tools":[
                {"type":"function", "name":"wait", "parameters":{"type":"object"}}
            ]},
            {"type":"web_search", "external_web_access":false}
        ]);
        let reasoning = json!({"effort":"low", "context":"all_turns"});
        let request = request(json!({
            "model":"fixture-model",
            "input":[
                {"type":"additional_tools", "id":"at_fixture", "role":"developer", "tools":tools},
                {"type":"message", "role":"developer", "content":[
                    {"type":"input_text", "text":"instructions"}
                ]}
            ],
            "reasoning":reasoning,
            "client_metadata":{
                "ws_request_header_x_openai_internal_codex_responses_lite":"true"
            }
        }));
        let config: Config = toml::from_str(
            "[models.fixture-model]\nresponses_lite = false\nnative_web_search = true",
        )
        .unwrap();
        let route = config.resolve_route("fixture-model", None).unwrap();
        validate(&request, &route).unwrap();
        let body = prepare(
            &request,
            &route,
            "a",
            "g",
            &ReasoningSigner::new([0; 32]),
            None,
        )
        .unwrap();
        assert_eq!(body["tools"], tools);
        assert_eq!(body["reasoning"], reasoning);
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        assert_eq!(body["input"][0]["role"], "developer");
        assert!(body.get("client_metadata").is_none());
        let disabled: Config =
            toml::from_str("[models.fixture-model]\nresponses_lite = false").unwrap();
        let disabled = disabled.resolve_route("fixture-model", None).unwrap();
        assert_eq!(
            validate(&request, &disabled).unwrap_err().code,
            "unsupported_model_capability"
        );
    }

    #[test]
    fn lite_keeps_ordered_batches_with_signed_history_and_target_search_policy() {
        let config: Config = toml::from_str(
            r#"
            [aliases]
            client = "target"
            [models.target]
            responses_lite = true
            native_web_search = true
            [models.disabled]
            responses_lite = true
            "#,
        )
        .unwrap();
        let route = config.resolve_route("client", None).unwrap();
        let disabled = config.resolve_route("disabled", None).unwrap();
        let signer = ReasoningSigner::new([7; 32]);
        let signed = signer
            .sign("a", "g", "target", "rs_fixture", "opaque")
            .unwrap();
        let mut input = json!([
            {"type":"additional_tools", "role":"developer", "id":"batch1", "tools":[
                {"type":"custom", "name":"exec", "format":{"type":"text"}}
            ]},
            {"type":"reasoning", "id":"rs_fixture", "summary":[], "encrypted_content":signed},
            {"type":"custom_tool_call", "call_id":"c", "name":"exec", "input":"fixture\n"},
            {"type":"additional_tools", "role":"developer", "id":"batch2", "tools":[
                {"type":"web_search", "external_web_access":false}
            ]},
            {"type":"custom_tool_call_output", "call_id":"c", "output":"result"}
        ]);
        let request = request(json!({
            "model":"client", "input":input, "tool_choice":"required", "tools":null,
            "reasoning":{"context":"current_turn"}, "client_metadata":{"private":"fixture"}
        }));
        assert_eq!(
            validate(&request, &disabled).unwrap_err().code,
            "unsupported_model_capability"
        );
        validate(&request, &route).unwrap();
        assert_eq!(
            prepare(&request, &route, "a", "changed", &signer, None)
                .unwrap_err()
                .code,
            "incompatible_reasoning_state"
        );
        let body = prepare(&request, &route, "a", "g", &signer, None).unwrap();
        input[1]["encrypted_content"] = json!("opaque");
        assert_eq!(
            body,
            json!({
                "model":"target", "input":input, "tool_choice":"required", "store":false,
                "stream":true, "reasoning":{"context":"current_turn"}
            })
        );
    }

    #[test]
    fn route_rejects_incompatible_catalog_layouts_before_dispatch() {
        let config: Config = toml::from_str(
            "[models.full]\nresponses_lite = false\n[models.lite]\nresponses_lite = true",
        )
        .unwrap();
        let full = config.resolve_route("full", None).unwrap();
        let lite = config.resolve_route("lite", None).unwrap();
        let first = json!({"type":"additional_tools", "role":"developer", "tools":[
            {"type":"function", "name":"first"}
        ]});
        let later = json!({"type":"additional_tools", "role":"developer", "tools":[
            {"type":"function", "name":"later"}
        ]});
        let message = json!({"role":"user", "content":"hello"});
        for input in [json!([message, later]), json!([first, message, later])] {
            let incremental = request(json!({"model":"fixture", "input":input}));
            validate(&incremental, &lite).unwrap();
            assert_eq!(
                validate(&incremental, &full).unwrap_err().code,
                "unsupported_model_capability"
            );
        }
        for classic in [
            json!({"model":"fixture", "input":"hello", "tools":first["tools"]}),
            json!({"model":"fixture", "input":"hello", "client_metadata":{
                "ws_request_header_x_openai_internal_codex_responses_lite":"true"
            }}),
        ] {
            let classic = request(classic);
            validate(&classic, &full).unwrap();
            assert_eq!(
                validate(&classic, &lite).unwrap_err().code,
                "unsupported_model_capability"
            );
        }
    }

    #[test]
    fn route_must_authorize_explicit_tier() {
        let default = Config::default();
        let basic = default.resolve_route("gpt-5.5", None).unwrap();
        let fast = default.resolve_route("gpt-5.5-fast", None).unwrap();
        let request =
            request(json!({"model":"gpt-5.5-fast", "input":"prompt", "service_tier":"priority"}));
        assert_eq!(
            validate(&request, &basic).unwrap_err().code,
            "service_tier_route_conflict"
        );
        validate(&request, &fast).unwrap();
        let body = prepare(
            &request,
            &fast,
            "a",
            "g",
            &ReasoningSigner::new([0; 32]),
            None,
        )
        .unwrap();
        assert_eq!(body["service_tier"], "priority");
        assert_eq!(body["model"], "gpt-5.5");
        assert_eq!(body["input"][0]["content"][0]["text"], "prompt");
    }

    #[test]
    fn hosted_search_requires_opt_in_on_the_resolved_target() {
        let config: Config = toml::from_str(
            r#"
            [aliases]
            "gpt-5.5" = "fixture-target"
            [model_mappings.codex_cli]
            "gpt-5.5" = { codex = "fixture-target" }
            [models.fixture-target]
            responses_lite = false
            native_web_search = true
            "#,
        )
        .unwrap();
        let startup = config.resolve_route("gpt-5.5", None).unwrap();
        let selected = config.resolve_selected_route("gpt-5.5", "codex").unwrap();
        let disabled = Config::default().resolve_route("gpt-5.5", None).unwrap();
        let signer = ReasoningSigner::new([0; 32]);
        for access in [false, true] {
            let tools = json!([{"type":"web_search", "external_web_access": access}]);
            let request = request(json!({"model":"gpt-5.5", "input":"prompt", "tools":tools}));
            assert_eq!(
                validate(&request, &disabled).unwrap_err().code,
                "unsupported_model_capability"
            );
            for route in [&startup, &selected] {
                validate(&request, route).unwrap();
                let body = prepare(&request, route, "a", "g", &signer, None).unwrap();
                assert_eq!(body["model"], "fixture-target");
                assert_eq!(body["tools"], tools);
            }
        }
        let history = request(json!({"model":"gpt-5.5", "input":[
            {"type":"web_search_call", "id":"ws_fixture", "action":{"type":"search","query":"test"}}
        ]}));
        assert_eq!(
            validate(&history, &disabled).unwrap_err().code,
            "unsupported_model_capability"
        );
        validate(&history, &selected).unwrap();
    }

    #[test]
    fn unwraps_reasoning_only_for_the_selected_identity_and_item() {
        let signer = ReasoningSigner::new([7; 32]);
        let signature = signer
            .sign("a", "g", "gpt-5.5", "rs_fixture", "opaque fixture")
            .unwrap();
        let default = Config::default();
        let route = default.resolve_route("gpt-5.5", None).unwrap();
        let other = default.resolve_route("gpt-5.4", None).unwrap();
        let value = |id: &str, signature: &str| {
            json!({"model":"gpt-5.5", "input":[
                {"type":"reasoning","id":id,"summary":[],"content":null,"encrypted_content":signature}
            ]})
        };
        let valid = request(value("rs_fixture", &signature));
        for (candidate, account, generation) in
            [(&route, "b", "g"), (&route, "a", "new"), (&other, "a", "g")]
        {
            assert_eq!(
                prepare(&valid, candidate, account, generation, &signer, None)
                    .unwrap_err()
                    .code,
                "incompatible_reasoning_state"
            );
        }
        let wrong_id = request(value("rs_other", &signature));
        assert_eq!(
            prepare(&wrong_id, &route, "a", "g", &signer, None)
                .unwrap_err()
                .code,
            "incompatible_reasoning_state"
        );
        let forged = ReasoningSigner::new([8; 32])
            .sign("a", "g", "gpt-5.5", "rs_fixture", "opaque fixture")
            .unwrap();
        let raw = request(value("rs_fixture", &forged));
        assert_eq!(
            prepare(&raw, &route, "a", "g", &signer, None)
                .unwrap_err()
                .code,
            "incompatible_reasoning_state"
        );
        let output = prepare(&valid, &route, "a", "g", &signer, None).unwrap();
        assert_eq!(output["input"][0]["encrypted_content"], "opaque fixture");
        assert!(output["input"][0]["content"].is_null());
    }
}
