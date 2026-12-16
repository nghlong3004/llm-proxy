//! Public Responses surface. Never copy a provider envelope, private item fields,
//! or arbitrary nested metadata to the client, including on terminal snapshots.
use super::*;

pub(super) fn frame(payload: Value) -> GenerationEvent {
    GenerationEvent::NativeFrame(NativeFrame {
        payload,
        completion: None,
    })
}

// The tracker already validated these fields, including nested URL annotations.
// Keep original fragment boundaries (even empty deltas), not a synthesized diff.
pub(super) fn public_fragment(event: &mut Value) -> Result<(), ProxyError> {
    let ty = string(event, "type")?;
    let summary = ty.starts_with("response.reasoning_summary_");
    let text = ty.starts_with("response.output_text.");
    let part = ty.contains("_part.");
    let annotation = ty == "response.output_text.annotation.added";
    let tool = ty.starts_with("response.function_call_arguments.")
        || ty.starts_with("response.custom_tool_call_input.");
    let field = if ty.ends_with(".delta") {
        "delta"
    } else if part {
        "part"
    } else if annotation {
        "annotation"
    } else if ty == "response.function_call_arguments.done" {
        "arguments"
    } else if ty == "response.custom_tool_call_input.done" {
        "input"
    } else if ty == "response.refusal.done" {
        "refusal"
    } else {
        "text"
    };
    let object = event
        .as_object_mut()
        .ok_or_else(|| ProxyError::protocol("Invalid native fragment"))?;
    object.retain(|key, _| {
        matches!(key.as_str(), "type" | "item_id" | "output_index")
            || key == field
            || (tool && matches!(key.as_str(), "call_id" | "name" | "namespace"))
            || (summary && key == "summary_index")
            || (!tool && !summary && key == "content_index")
            || (annotation && key == "annotation_index")
            || (text && !annotation && matches!(key.as_str(), "annotations" | "logprobs"))
    });
    if part && let Some(part) = object.get_mut("part").and_then(Value::as_object_mut) {
        let refusal = part["type"] == "refusal";
        part.retain(|key, _| {
            key == "type"
                || key == if refusal { "refusal" } else { "text" }
                || (!summary && !refusal && matches!(key.as_str(), "annotations" | "logprobs"))
        });
    }
    Ok(())
}

impl Item {
    // One validated view for streamed items, terminal-only items, and providers
    // that omit response.output after emitting output_item.done.
    pub(super) fn public(&self, added: bool) -> Value {
        let mut item = match &self.body {
            Body::Message { parts, phase } => {
                let mut item = json!({"type":"message", "role":"assistant"});
                item["content"] = Value::Array(
                    parts
                        .iter()
                        .map(|part| {
                            if part.kind == ItemDeltaKind::Refusal {
                                return json!({"type":"refusal", "refusal":part.text});
                            }
                            let mut text = json!({"type":"output_text", "text":part.text});
                            text["annotations"] = Value::Array(
                                part.citations
                                    .iter()
                                    .filter(|c| c.end_index <= part.text.len())
                                    .map(|c| {
                                        json!({
                                            "type":"url_citation", "title":c.title, "url":c.url,
                                            "start_index":c.start_index, "end_index":c.end_index,
                                        })
                                    })
                                    .collect(),
                            );
                            text
                        })
                        .collect(),
                );
                if let Some(phase) = phase {
                    item["phase"] = json!(phase);
                }
                item
            }
            Body::Reasoning {
                summary, signature, ..
            } => {
                let mut item = json!({"type":"reasoning"});
                item["summary"] = Value::Array(
                    summary
                        .iter()
                        .map(|p| json!({"type":"summary_text", "text":p.text}))
                        .collect(),
                );
                if let Some(signature) = signature {
                    item["encrypted_content"] = json!(signature);
                }
                item
            }
            Body::Call {
                kind,
                call_id,
                name,
                namespace,
                input,
            } => {
                let ty = if *kind == InputKind::Function {
                    "function_call"
                } else {
                    "custom_tool_call"
                };
                let mut item = json!({"type":ty,"call_id":call_id,"name":name});
                item[kind.field()] = json!(input.text);
                if let Some(ns) = namespace {
                    item["namespace"] = json!(ns);
                }
                item
            }
            Body::Result {
                kind,
                call_id,
                name,
                namespace,
                output,
            } => {
                let ty = if *kind == InputKind::Function {
                    "function_call_output"
                } else {
                    "custom_tool_call_output"
                };
                let mut item = json!({"type":ty,"call_id":call_id,"output":output});
                if let Some(name) = name {
                    item["name"] = json!(name);
                }
                if let Some(ns) = namespace {
                    item["namespace"] = json!(ns);
                }
                item
            }
            Body::Search { call_id, arguments } => {
                let mut item =
                    json!({"type":"tool_search_call","call_id":call_id,"execution":"client"});
                item["arguments"] = arguments.clone().unwrap_or_else(|| json!({}));
                item
            }
            Body::HostedSearch { action, .. } => {
                let mut item = json!({"type":"web_search_call"});
                if let Some(action) = action {
                    item["action"] = action.clone();
                }
                item
            }
        };
        if let Some(id) = &self.id {
            item["id"] = json!(id);
        }
        item["status"] = json!(if added {
            "in_progress"
        } else if self.phase == Phase::Done {
            "completed"
        } else {
            "incomplete"
        });
        item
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
            Value::Array(self.items.values().map(|item| item.public(false)).collect());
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
