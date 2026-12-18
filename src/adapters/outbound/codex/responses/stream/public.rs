//! Public Responses surface. Never copy a provider envelope, private item fields,
//! or arbitrary nested metadata to the client, including on terminal snapshots.
use super::*;

pub(super) fn frame(payload: Value) -> GenerationEvent {
    GenerationEvent::NativeFrame(NativeFrame {
        payload,
        completion: None,
    })
}

/// Strip provider-only data without decoding or rewriting tool argument strings.
pub(super) fn redact(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            let reasoning = fields.get("type").is_some_and(|ty| ty == "reasoning");
            fields.retain(|key, _| {
                if reasoning && !matches!(key.as_str(), "type" | "id" | "status" | "summary") {
                    return false;
                }
                !matches!(
                    key.as_str(),
                    "private"
                        | "debug"
                        | "metadata"
                        | "client_metadata"
                        | "authorization"
                        | "api_key"
                        | "access_token"
                        | "refresh_token"
                        | "headers"
                        | "account_id"
                        | "encrypted_content"
                        | "encrypted_function_args"
                        | "obfuscation"
                )
            });
            fields.values_mut().for_each(redact);
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

impl NativeRelay {
    fn envelope(&self, status: &str) -> Value {
        json!({
            "object":"response", "id":self.public_id, "model":self.client_model,
            "created_at":self.created_at, "status":status, "output":[], "store":false,
            "usage":null, "error":null, "incomplete_details":null,
        })
    }

    // Delay public handshakes until the first validated output. If the account
    // rotates, neither its response ID nor a misleading start reaches the client.
    pub(super) fn start(&mut self, out: &mut Vec<GenerationEvent>) {
        if self.public_id.is_some() {
            return;
        }
        self.public_id = Some(
            self.id
                .clone()
                .unwrap_or_else(|| format!("resp_{}", uuid::Uuid::new_v4().simple())),
        );
        self.created_at.get_or_insert_with(crate::domain::time::now);
        for ty in ["response.created", "response.in_progress"] {
            out.push(frame(
                json!({"type":ty,"response":self.envelope("in_progress")}),
            ));
        }
    }

    pub(super) fn terminal_payload(
        &self,
        response: &Value,
        usage: &Usage,
        reason: &StopReason,
    ) -> Value {
        let status = if reason.incomplete() {
            "incomplete"
        } else {
            "completed"
        };
        let mut public = self.envelope(status);
        public["output"] =
            Value::Array(self.items.values().map(|item| item.value.clone()).collect());
        if let Some(end_turn) = response["end_turn"].as_bool() {
            public["end_turn"] = json!(end_turn);
        }
        if let Some(completed) = response["completed_at"].as_u64() {
            public["completed_at"] = json!(completed);
        }
        if reason.incomplete()
            && let Some(
                detail @ ("max_output_tokens" | "content_filter" | "model_context_window_exceeded"),
            ) = response["incomplete_details"]["reason"].as_str()
        {
            public["incomplete_details"] = json!({"reason":detail});
        }
        let total = response["usage"]["total_tokens"]
            .as_u64()
            .unwrap_or_else(|| usage.input.saturating_add(usage.output));
        public["usage"] = json!({
            "input_tokens":usage.input, "output_tokens":usage.output, "total_tokens":total,
            "input_tokens_details":{"cached_tokens":usage.cached},
            "output_tokens_details":{"reasoning_tokens":usage.reasoning},
        });
        let mut payload = json!({"type": format!("response.{status}")});
        payload["response"] = public;
        payload
    }
}
