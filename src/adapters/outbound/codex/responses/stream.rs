//! Forward Responses events without interpreting tool schemas or tool arguments.
//! Track just enough state for buffered clients, signed replay and safe failover.
mod public;
use super::reasoning::ReasoningSigner;
use crate::domain::{
    error::{FailureKind, ProxyError},
    *,
};
use axum::http::HeaderMap;
use public::{frame, redact};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_INDEX: usize = 4096;

struct Item {
    value: Value,
    done: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Added,
    Done,
    CompletedSnapshot,
    IncompleteSnapshot,
}

fn index(event: &Value) -> Result<usize, ProxyError> {
    event["output_index"]
        .as_u64()
        .filter(|i| *i < MAX_INDEX as u64)
        .map(|i| i as usize)
        .ok_or_else(|| ProxyError::protocol("Invalid native output index"))
}

fn optional_string<'a>(value: &'a Value, field: &str) -> Result<Option<&'a str>, ProxyError> {
    match value.get(field) {
        Some(Value::String(text)) => Ok(Some(text)),
        None | Some(Value::Null) => Ok(None),
        _ => Err(ProxyError::protocol("Invalid Responses string field")),
    }
}

pub(crate) struct NativeRelay {
    client_model: String,
    model: String,
    account: String,
    generation: String,
    signer: ReasoningSigner,
    estimated_input: u64,
    include_encrypted: bool,
    id: Option<String>,
    public_id: Option<String>,
    created_at: Option<u64>,
    finished: bool,
    retained: usize,
    items: BTreeMap<usize, Item>,
}

impl NativeRelay {
    pub(crate) fn new(
        client_model: String,
        model: String,
        account: String,
        generation: String,
        signer: ReasoningSigner,
        estimated_input: u64,
        include_encrypted: bool,
    ) -> Self {
        Self {
            client_model,
            model,
            account,
            generation,
            signer,
            estimated_input,
            include_encrypted,
            id: None,
            public_id: None,
            created_at: None,
            finished: false,
            retained: 0,
            items: BTreeMap::new(),
        }
    }

    pub(crate) fn finished(&self) -> bool {
        self.finished
    }

    fn observe_id(&mut self, response: &Value) -> Result<(), ProxyError> {
        if let Some(id) = optional_string(response, "id")? {
            match &self.id {
                Some(current) if current != id => {
                    return Err(ProxyError::protocol("Native response ID changed"));
                }
                Some(_) => {}
                None => {
                    if id.is_empty() || id.len() > 256 {
                        return Err(ProxyError::protocol("Invalid response ID"));
                    }
                    self.id = Some(id.into());
                }
            }
        }
        Ok(())
    }

    /// Only an ID supplied by upstream can bind the next incremental turn.
    pub(crate) fn continuation_id(&self) -> Option<String> {
        self.id
            .clone()
            .filter(|id| Some(id) == self.public_id.as_ref())
    }

    fn account_bytes(&mut self, bytes: usize) -> Result<(), ProxyError> {
        self.retained = self.retained.saturating_add(bytes);
        if self.retained > MAX_GENERATED_BYTES {
            return Err(ProxyError::protocol("Native output exceeds 16 MiB"));
        }
        Ok(())
    }

    fn item(
        &mut self,
        index: usize,
        raw: &Value,
        source: Source,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        let kind = raw["type"]
            .as_str()
            .ok_or_else(|| ProxyError::protocol("Missing native item type"))?;
        let done = matches!(source, Source::Done | Source::CompletedSnapshot);
        let cipher = if kind == "reasoning" {
            optional_string(raw, "encrypted_content")?
        } else {
            None
        };
        let mut value = raw.clone();
        redact(&mut value);
        if let Some(old) = self.items.get(&index) {
            for field in ["id", "type", "call_id", "name", "namespace", "phase"] {
                if let Some(previous) = old.value.get(field).filter(|v| !v.is_null()) {
                    if value.get(field).is_none_or(Value::is_null) {
                        value[field] = previous.clone();
                    } else if value[field] != *previous {
                        return Err(ProxyError::protocol("Response item identity changed"));
                    }
                }
            }
            if old.done {
                if source == Source::Added
                    || ["content", "summary", "arguments", "input"]
                        .iter()
                        .any(|key| value.get(*key).is_some() && value[*key] != old.value[*key])
                {
                    return Err(ProxyError::protocol("Completed response item changed"));
                }
                // Keep the first signature even if the snapshot rotates ciphertext.
                return Ok(());
            }
        }
        if done
            && self.include_encrypted
            && let Some(cipher) = cipher
        {
            let signature = value["id"]
                .as_str()
                .and_then(|id| {
                    self.signer
                        .sign(&self.account, &self.generation, &self.model, id, cipher)
                })
                .ok_or_else(|| ProxyError::protocol("Invalid encrypted reasoning state"))?;
            value["encrypted_content"] = Value::String(signature);
        }
        if let Some(old) = self.items.remove(&index) {
            self.retained = self
                .retained
                .saturating_sub(json_retained_bytes(&old.value)?);
        }
        self.account_bytes(json_retained_bytes(&value)?)?;
        self.start(out);
        if source != Source::IncompleteSnapshot {
            let ty = if done {
                "response.output_item.done"
            } else {
                "response.output_item.added"
            };
            out.push(frame(json!({"type":ty,"output_index":index,"item":value})));
        }
        self.items.insert(index, Item { value, done });
        Ok(())
    }

    fn fragment(
        &mut self,
        mut event: Value,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        let ty = event["type"].as_str().unwrap_or_default();
        if !ty.starts_with("response.")
            || ty.len() > 160
            || !ty
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(ProxyError::protocol("Invalid native event name"));
        }
        if ty.starts_with("response.reasoning") && !ty.starts_with("response.reasoning_summary_") {
            // Raw model reasoning stays private. Only summary events may be public.
            out.push(GenerationEvent::Ping);
            return Ok(());
        }
        if event.get("output_index").is_some()
            && let Some(item) = self.items.get(&index(&event)?)
        {
            for (key, field) in [("item_id", "id"), ("call_id", "call_id")] {
                if !event[key].is_null()
                    && !item.value[field].is_null()
                    && event[key] != item.value[field]
                {
                    return Err(ProxyError::protocol("Response fragment identity changed"));
                }
            }
        }
        if let Some(delta) = event["delta"].as_str() {
            self.account_bytes(delta.len())?;
        }
        redact(&mut event);
        self.start(out);
        out.push(frame(event));
        Ok(())
    }

    fn terminal(
        &mut self,
        response: &Value,
        incomplete: bool,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        self.observe_id(response)?;
        if self.created_at.is_none() {
            self.created_at = response["created_at"].as_u64();
        }
        self.start(out);
        let expected = if incomplete {
            "incomplete"
        } else {
            "completed"
        };
        if optional_string(response, "status")?.is_some_and(|status| status != expected) {
            return Err(ProxyError::protocol(
                "Native terminal response status changed",
            ));
        }
        if let Some(output) = response["output"].as_array() {
            if output.len() > MAX_INDEX {
                return Err(ProxyError::protocol("Too many native response items"));
            }
            if !incomplete
                && !output.is_empty()
                && self
                    .items
                    .last_key_value()
                    .is_some_and(|(&index, _)| index >= output.len())
            {
                return Err(ProxyError::protocol(
                    "Native terminal response omitted a streamed item",
                ));
            }
            let source = if incomplete {
                Source::IncompleteSnapshot
            } else {
                Source::CompletedSnapshot
            };
            for (index, item) in output.iter().enumerate() {
                self.item(index, item, source, out)?;
            }
        }
        let reason = if incomplete {
            match response
                .pointer("/incomplete_details/reason")
                .and_then(Value::as_str)
            {
                Some("max_output_tokens") => StopReason::MaxTokens,
                Some("content_filter") => StopReason::ContentFiltered,
                Some("model_context_window_exceeded") => StopReason::ModelContextWindowExceeded,
                _ => StopReason::Incomplete,
            }
        } else {
            if self
                .items
                .last_key_value()
                .is_some_and(|(&index, _)| index + 1 != self.items.len())
            {
                return Err(ProxyError::protocol(
                    "Native response completed with missing output indices",
                ));
            }
            if self.items.values().any(|item| !item.done) {
                return Err(ProxyError::protocol(
                    "Native response completed with an unfinished item",
                ));
            }
            if self.items.values().any(|item| {
                matches!(
                    item.value["type"].as_str(),
                    Some("function_call" | "custom_tool_call" | "tool_search_call")
                )
            }) {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            }
        };
        let usage = |path: &str| response.pointer(path).and_then(Value::as_u64);
        let usage = Usage {
            input: usage("/usage/input_tokens").unwrap_or(self.estimated_input),
            output: usage("/usage/output_tokens").unwrap_or_default(),
            cached: usage("/usage/input_tokens_details/cached_tokens").unwrap_or_default(),
            reasoning: usage("/usage/output_tokens_details/reasoning_tokens").unwrap_or_default(),
        };
        let payload = self.terminal_payload(response, &usage, &reason);
        if incomplete {
            self.id = None;
        }
        self.finished = true;
        out.push(GenerationEvent::NativeFrame(NativeFrame {
            payload,
            completion: Some((usage, reason)),
        }));
        Ok(())
    }

    #[cfg(test)]
    fn accept(&mut self, event: &Value) -> Result<Vec<GenerationEvent>, ProxyError> {
        self.accept_with_headers(event.clone(), &HeaderMap::new())
    }

    pub(crate) fn accept_with_headers(
        &mut self,
        wire: Value,
        headers: &HeaderMap,
    ) -> Result<Vec<GenerationEvent>, ProxyError> {
        if self.finished {
            return Ok(Vec::new());
        }
        let event = &wire;
        json_retained_bytes(event)?;
        let ty = event["type"]
            .as_str()
            .ok_or_else(|| ProxyError::protocol("Missing native event type"))?;
        let reports_error = !event.get("error").is_none_or(Value::is_null)
            || !event.pointer("/response/error").is_none_or(Value::is_null);
        let status = event["status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(200);
        if let Some(error) = super::quota::classify(status, event, headers, crate::domain::time::now())
            // The legacy classifier treats non-token incomplete terminals as generic failures.
            && !(ty == "response.incomplete" && error.kind == FailureKind::Upstream
                && error.upstream_status == Some(200) && !reports_error)
        {
            return Err(error);
        }
        let mut out = Vec::new();
        match ty {
            "codex.rate_limits" => {
                out.push(GenerationEvent::QuotaSnapshot(event.clone()));
            }
            "response.created" | "response.in_progress" => {
                let response = event.get("response").unwrap_or(&Value::Null);
                self.observe_id(response)?;
                if self.public_id.is_none() && self.created_at.is_none() {
                    self.created_at = response["created_at"].as_u64();
                }
                out.push(GenerationEvent::Ping);
            }
            // The pinned client distinguishes these control notifications from semantic items.
            "keepalive"
            | "response.metadata"
            | "codex.response.metadata"
            | "responsesapi.websocket_timing" => out.push(GenerationEvent::Ping),
            "response.output_item.added" | "response.output_item.done" => {
                let source = if ty == "response.output_item.added" {
                    Source::Added
                } else {
                    Source::Done
                };
                let wire = event
                    .get("item")
                    .ok_or_else(|| ProxyError::protocol("Native item event has no item"))?;
                self.item(index(event)?, wire, source, &mut out)?;
            }
            "response.completed" | "response.incomplete" => {
                if reports_error {
                    return Err(ProxyError::new(
                        502,
                        FailureKind::Upstream,
                        "Codex reported a terminal error",
                    ));
                }
                let response = event.get("response").unwrap_or(event);
                if !response.is_object() {
                    return Err(ProxyError::protocol(
                        "Invalid native terminal response object",
                    ));
                }
                self.terminal(response, ty == "response.incomplete", &mut out)?;
            }
            "response.cancelled" => {
                return Err(ProxyError::new(
                    502,
                    FailureKind::Upstream,
                    "Codex cancelled the response",
                ));
            }
            _ => self.fragment(wire, &mut out)?,
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload(event: &GenerationEvent) -> &Value {
        let GenerationEvent::NativeFrame(frame) = event else {
            panic!("Expected native frame")
        };
        &frame.payload
    }

    fn translator(include_encrypted: bool) -> NativeRelay {
        NativeRelay::new(
            "client-model".into(),
            "provider-model".into(),
            "account".into(),
            "generation".into(),
            ReasoningSigner::new([1; 32]),
            10,
            include_encrypted,
        )
    }

    #[test]
    fn handshakes_preserve_id_without_starting_the_output() {
        let mut t = translator(false);
        for ty in ["response.created", "response.in_progress"] {
            let events = t
                .accept(&json!({ "type": ty, "response": { "id": "resp_real" } }))
                .unwrap();
            assert!(matches!(events.as_slice(), [GenerationEvent::Ping]));
        }
        let events = t
            .accept(&json!({
                "type": "response.output_item.added", "output_index": 2,
                "item": { "type": "message", "id": "msg_real", "role": "assistant", "content": [] }
            }))
            .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(payload(&events[0])["type"], "response.created");
        assert_eq!(payload(&events[0])["response"]["id"], "resp_real");
        assert_eq!(payload(&events[1])["response"]["model"], "client-model");
        assert_eq!(payload(&events[2])["output_index"], 2);
        assert_eq!(payload(&events[2])["item"]["id"], "msg_real");
    }

    #[test]
    fn completed_snapshot_reconstructs_authoritative_item_parts() {
        let mut t = translator(false);
        for frame in [
            json!({
                "type": "response.output_item.added", "output_index": 1,
                "item": { "type": "message", "id": "m", "content": [] }
            }),
            json!({
                "type": "response.output_text.delta", "output_index": 1, "content_index": 0,
                "item_id": "m", "delta": "hel"
            }),
        ] {
            t.accept(&frame).unwrap();
        }
        let events = t.accept(&json!({
            "type": "response.completed", "response": {
                "status": "completed", "usage": { "input_tokens": 12, "output_tokens": 6 },
                "output": [
                    { "type": "custom_tool_call", "id": "c0", "call_id": "call_1", "name": "patch", "input": "literal input" },
                    { "type": "message", "id": "m", "status": "completed", "content": [
                        { "type": "output_text", "text": "hello" },
                        { "type": "refusal", "refusal": "no" }
                    ] }
                ]
            }
        })).unwrap();
        assert_eq!(events.len(), 3);
        for (i, event) in events[..2].iter().enumerate() {
            assert_eq!(payload(event)["type"], "response.output_item.done");
            assert_eq!(payload(event)["output_index"], i);
            assert_eq!(
                payload(event)["item"],
                payload(&events[2])["response"]["output"][i]
            );
        }
        assert_eq!(payload(&events[0])["item"]["input"], "literal input");
        assert_eq!(payload(&events[1])["item"]["content"][0]["text"], "hello");
        assert_eq!(payload(&events[1])["item"]["content"][1]["refusal"], "no");
        assert!(matches!(
            events[2].completion(),
            Some((
                Usage {
                    input: 12,
                    output: 6,
                    ..
                },
                StopReason::ToolUse
            ))
        ));
        assert!(t.finished());
    }

    #[test]
    fn incomplete_terminals_do_not_finish_partial_tool_calls() {
        for (upstream, expected) in [
            ("max_output_tokens", StopReason::MaxTokens),
            ("content_filter", StopReason::ContentFiltered),
        ] {
            let mut t = translator(false);
            t.accept(&json!({
                "type": "response.output_item.added", "output_index": 0,
                "item": { "type": "function_call", "id": "fc0", "call_id": "c", "name": "read", "arguments": "" }
            })).unwrap();
            t.accept(&json!({
                "type": "response.function_call_arguments.delta", "output_index": 0,
                "item_id": "fc0", "delta": "{\"path\":"
            }))
            .unwrap();
            let events = t
                .accept(&json!({
                    "type": "response.incomplete", "response": {
                        "status": "incomplete", "incomplete_details": { "reason": upstream },
                        "output": [{ "type": "function_call", "id": "fc0", "call_id": "c",
                            "name": "read", "status": "incomplete", "arguments": "{\"path\":" }]
                    }
                }))
                .unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].completion().unwrap().1, &expected);
            assert_eq!(
                payload(&events[0])["response"]["output"][0]["status"],
                "incomplete"
            );
        }
    }

    #[test]
    fn completed_response_cannot_close_an_open_item_without_authoritative_content() {
        let mut t = translator(false);
        t.accept(&json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": { "type": "message", "id": "m", "content": [] }
        }))
        .unwrap();
        assert!(
            t.accept(&json!({ "type": "response.completed", "response": { "output": [] } }))
                .is_err()
        );
        assert!(!t.finished());
    }

    #[test]
    fn delta_identity_must_match_streamed_call() {
        for invalid in [
            json!({ "type": "response.function_call_arguments.delta", "item_id": "other", "output_index": 0, "delta": "x" }),
            json!({ "type": "response.function_call_arguments.done", "item_id": "f", "call_id": "other", "output_index": 0, "arguments": "ab" }),
            json!({ "type": "response.output_item.done", "output_index": 0,
                "item": { "type": "function_call", "id": "f", "call_id": "other", "name": "n", "arguments": "ab" } }),
        ] {
            let mut t = translator(false);
            t.accept(&json!({
                "type": "response.output_item.added", "output_index": 0,
                "item": { "type": "function_call", "id": "f", "call_id": "c", "name": "n" }
            }))
            .unwrap();
            t.accept(&json!({ "type": "response.function_call_arguments.delta", "item_id": "f", "output_index": 0, "delta": "a" })).unwrap();
            assert!(
                t.accept(&invalid).is_err(),
                "Accepted inconsistent frame: {invalid}"
            );
        }
    }

    #[test]
    fn closed_message_cannot_gain_parts_in_the_completed_snapshot() {
        let mut t = translator(false);
        t.accept(&json!({
            "type": "response.output_item.done", "output_index": 0,
            "item": { "type": "message", "id": "m", "content": [{ "type": "output_text", "text": "done" }] }
        })).unwrap();
        assert!(t.accept(&json!({
            "type": "response.completed", "response": { "output": [
                { "type": "message", "id": "m", "content": [
                    { "type": "output_text", "text": "done" }, { "type": "output_text", "text": "late" }
                ] }
            ] }
        })).is_err());
    }

    fn reasoning_item(cipher: &str) -> Value {
        json!({
            "type": "reasoning", "id": "rs_fixture", "encrypted_content": cipher,
            "summary": [{"type": "summary_text", "text": "summary"}]
        })
    }

    #[test]
    fn reasoning_ciphertext_is_signed_once_at_first_completion() {
        for (added, snapshot) in [("draft", "final"), ("final", "other"), ("draft", "other")] {
            let mut t = translator(true);
            let start = t
                .accept(&json!({
                    "type": "response.output_item.added", "output_index": 0,
                    "item": reasoning_item(added)
                }))
                .unwrap();
            assert!(
                payload(start.last().unwrap())["item"]
                    .get("encrypted_content")
                    .is_none()
            );
            let done = t
                .accept(&json!({
                    "type": "response.output_item.done", "output_index": 0,
                    "item": reasoning_item("final")
                }))
                .unwrap();
            assert_eq!(done.len(), 1);
            let signature = payload(&done[0])["item"]["encrypted_content"]
                .as_str()
                .unwrap();
            let signer = ReasoningSigner::new([1; 32]);
            let replay = signer
                .verify(signature, "account", "generation", "provider-model")
                .unwrap();
            assert_eq!(replay.id, "rs_fixture");
            assert_eq!(replay.encrypted_content, "final");
            let terminal = t
                .accept(&json!({
                    "type": "response.completed",
                    "response": {"output": [reasoning_item(snapshot)]}
                }))
                .unwrap();
            assert_eq!(terminal.len(), 1);
            assert_eq!(
                payload(&terminal[0])["response"]["output"][0]["encrypted_content"],
                signature
            );
        }
    }

    #[test]
    fn reasoning_ciphertext_uses_the_terminal_snapshot_when_done_is_omitted() {
        let mut t = translator(true);
        t.accept(&json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": reasoning_item("draft")
        }))
        .unwrap();
        let terminal = t
            .accept(&json!({
                "type": "response.completed", "response": {"output": [reasoning_item("final")]}
            }))
            .unwrap();
        assert_eq!(terminal.len(), 2);
        let signature = payload(&terminal[0])["item"]["encrypted_content"]
            .as_str()
            .unwrap();
        assert_eq!(
            payload(&terminal[1])["response"]["output"][0]["encrypted_content"],
            signature
        );
        let replay = ReasoningSigner::new([1; 32])
            .verify(signature, "account", "generation", "provider-model")
            .unwrap();
        assert_eq!(replay.encrypted_content, "final");
    }

    #[test]
    fn reasoning_snapshots_still_validate_identity_summary_and_encrypted_type() {
        for (field, value) in [
            ("id", json!("rs_other")),
            (
                "summary",
                json!([{"type":"summary_text", "text":"different"}]),
            ),
            ("encrypted_content", json!({"unsupported":true})),
        ] {
            let mut t = translator(true);
            t.accept(&json!({
                "type": "response.output_item.done", "output_index": 0,
                "item": reasoning_item("final")
            }))
            .unwrap();
            let mut changed = reasoning_item("other");
            changed[field] = value;
            assert!(
                t.accept(&json!({
                    "type": "response.completed", "response": {"output": [changed]}
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn replay_signature_is_opt_in_and_scoped_to_upstream_identity() {
        let frame = json!({
            "type": "response.output_item.done", "output_index": 0,
            "item": { "type": "reasoning", "id": "r0", "encrypted_content": "ciphertext",
                "summary": [{ "type": "summary_text", "text": "summary" }] }
        });
        let events = translator(true).accept(&frame).unwrap();
        let signer = ReasoningSigner::new([1; 32]);
        let signature = payload(events.last().unwrap())["item"]["encrypted_content"]
            .as_str()
            .unwrap();
        assert_ne!(signature, "ciphertext");
        let replay = signer
            .verify(signature, "account", "generation", "provider-model")
            .unwrap();
        assert_eq!(replay.id, "r0");
        assert_eq!(replay.encrypted_content, "ciphertext");
        assert!(
            signer
                .verify(signature, "other", "generation", "provider-model")
                .is_none()
        );
        let events = translator(false).accept(&frame).unwrap();
        assert!(
            payload(events.last().unwrap())["item"]
                .get("encrypted_content")
                .is_none()
        );
    }

    #[test]
    fn errors_and_explicit_quota_stay_errors_before_output() {
        let mut t = translator(false);
        t.accept(&json!({ "type": "response.created" })).unwrap();
        let error = t.accept(&json!({
            "type": "response.failed", "response": { "error": { "code": "usage_limit_reached" } }
        })).unwrap_err();
        assert!(matches!(error.kind, FailureKind::Quota { .. }));
        let error = t.accept(&json!({ "type": "response.failed", "response": { "error": { "message": "upstream" } } })).unwrap_err();
        assert_eq!(error.kind, FailureKind::Upstream);
    }

    #[test]
    fn unknown_items_events_and_opaque_arguments_round_trip() {
        let mut t = translator(false);
        let item =
            json!({"type":"future_tool","id":"id","arguments":"[1]","options":{"flag":true}});
        let event =
            json!({"type":"response.tool_v2.delta","output_index":0,"delta":"x","custom":true});
        let events = t.accept(&event).unwrap();
        assert_eq!(payload(events.last().unwrap()), &event);
        let done = t
            .accept(&json!({"type":"response.output_item.done","output_index":0,"item":item}))
            .unwrap();
        assert_eq!(payload(&done[0])["item"], item);
        let terminal = t
            .accept(&json!({"type":"response.completed","response":{"output":[item]}}))
            .unwrap();
        assert_eq!(payload(&terminal[0])["response"]["output"][0], item);
    }

    #[test]
    fn namespaces_preserve_equal_local_names_but_not_conflicting_call_identity() {
        let call = |index, namespace| {
            json!({
                "type":"response.output_item.added", "output_index":index,
                "item":{"type":"function_call","id":format!("fc_{index}"),
                    "call_id":format!("call_{index}"),"namespace":namespace,"name":"lookup","arguments":""}
            })
        };
        let mut t = translator(false);
        for (index, expected) in [(0, "left"), (1, "right")] {
            let events = t.accept(&call(index, expected)).unwrap();
            let item = &payload(events.last().unwrap())["item"];
            assert_eq!(item["namespace"], expected);
            assert_eq!(item["name"], "lookup");
        }
        assert!(
            t.accept(&json!({
                "type":"response.output_item.done", "output_index":0,
                "item":{"type":"function_call","id":"fc_0","call_id":"call_0",
                    "namespace":"right","name":"lookup","arguments":"{}"}
            }))
            .is_err()
        );
    }

    #[test]
    fn private_controls_and_encrypted_fields_are_never_public() {
        let mut t = translator(false);
        for ty in ["codex.response.metadata", "response.reasoning_text.delta"] {
            assert!(
                t.accept(&json!({"type":ty,"delta":"private"}))
                    .unwrap()
                    .iter()
                    .all(|event| !event.commits_generation())
            );
        }
        let out = t.accept(&json!({
            "type":"response.output_item.done","output_index":0,
            "item":{"type":"function_call","arguments":"[1]","encrypted_function_args":["private"]}
        })).unwrap();
        let item = &payload(out.last().unwrap())["item"];
        assert_eq!(item["arguments"], "[1]");
        assert!(item.get("encrypted_function_args").is_none());
    }

    #[test]
    fn hosted_web_search_commits_on_start_and_ends_without_a_client_tool_turn() {
        for action in [
            json!({"type":"search", "query":"example", "queries":["sample"]}),
            json!({"type":"open_page", "url":"https://example.invalid"}),
            json!({"type":"find_in_page", "url":"https://example.invalid", "pattern":"sample"}),
        ] {
            let mut t = translator(false);
            let started = t
                .accept(&json!({
                    "type":"response.output_item.added", "output_index":0,
                    "item":{"type":"web_search_call", "id":"ws_fixture", "status":"in_progress"},
                }))
                .unwrap();
            assert!(started[0].commits_generation());
            assert_eq!(payload(started.last().unwrap())["item"]["id"], "ws_fixture");
            for kind in [
                "response.web_search_call.searching",
                "response.web_search_call.completed",
            ] {
                let progress = json!({"type":kind, "output_index":0, "item_id":"ws_fixture"});
                let events = t.accept(&progress).unwrap();
                assert_eq!(events.len(), 1);
                assert_eq!(payload(&events[0]), &progress);
            }
            let item = json!({
                "type":"web_search_call", "id":"ws_fixture", "status":"completed", "action":action,
            });
            let done = t
                .accept(&json!({
                    "type":"response.output_item.done", "output_index":0, "item":item,
                }))
                .unwrap();
            assert_eq!(payload(&done[0])["item"], item);
            let finish = t
                .accept(&json!({"type":"response.completed", "response":{"output":[item]}}))
                .unwrap();
            assert_eq!(finish.len(), 1);
            assert_eq!(finish[0].completion().unwrap().1, &StopReason::EndTurn);
        }
    }

    #[test]
    fn native_output_budget_rejects_excessive_indices_and_text() {
        let mut t = translator(false);
        let added = |index| {
            json!({
                "type": "response.output_item.added", "output_index": index,
                "item": { "type": "message", "id": "m", "content": [] }
            })
        };
        assert!(t.accept(&added(MAX_INDEX)).is_err());
        t.accept(&added(0)).unwrap();
        t.retained = MAX_GENERATED_BYTES;
        assert!(
            t.accept(&json!({
                "type": "response.output_text.delta", "output_index": 0, "content_index": 0,
                "item_id": "m", "delta": "x"
            }))
            .is_err()
        );
    }
}
