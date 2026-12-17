use crate::adapters::responses_search::{valid_action, valid_citation, valid_search_string};
use crate::domain::{
    GenerationRequest, NativeRequest, ReasoningEffort, RequestPurpose, ToolChoice,
    error::ProxyError,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const MAX_ITEMS: usize = 4096;
const MAX_MODEL_ID: usize = 256;
const MAX_TOOL_INPUT: usize = 1024 * 1024;
const MAX_REASONING_ENVELOPE: usize = 12 * 1024 * 1024;
const DEFAULT_NAMESPACE: &str = "functions";

pub(super) fn decode(value: Value) -> Result<GenerationRequest, ProxyError> {
    let Value::Object(body) = value else {
        return Err(ProxyError::invalid("Expected a JSON object"));
    };
    allowed_fields(
        &body,
        &[
            "model",
            "input",
            "instructions",
            "stream",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "reasoning",
            "include",
            "text",
            "store",
            "max_output_tokens",
            "prompt_cache_key",
            "client_metadata",
            "service_tier",
        ],
    )?;
    if body
        .get("store")
        .is_some_and(|value| value.as_bool() != Some(false))
    {
        return Err(ProxyError::invalid("Stored Responses are not supported"));
    }
    if body
        .get("service_tier")
        .is_some_and(|value| !matches!(value.as_str(), Some("priority" | "ultrafast")))
    {
        return Err(ProxyError::invalid("Unsupported service_tier value"));
    }
    // Advisory metadata never controls routing. Outbound strips it before dispatch.
    if let Some(metadata) = non_null(&body, "client_metadata")
        && !metadata
            .as_object()
            .is_some_and(|m| m.len() <= 32 && m.values().all(Value::is_string))
    {
        return Err(ProxyError::invalid("Invalid client metadata"));
    }
    let model = required_string(&body, "model")?;
    if model.len() > MAX_MODEL_ID || model.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ProxyError::invalid("Invalid model ID"));
    }
    let model = model.to_owned();
    let stream = boolean(&body, "stream")?.unwrap_or_default();
    optional_string(&body, "instructions")?;
    boolean(&body, "parallel_tool_calls")?;
    if optional_string(&body, "prompt_cache_key")?.is_some_and(|key| !super::valid_identifier(key))
    {
        return Err(ProxyError::invalid("Invalid prompt_cache_key"));
    }
    let input = body
        .get("input")
        .ok_or_else(|| ProxyError::invalid("input is required"))?;
    let mut catalog = Catalog::default();
    let hosted_search_history = if input.is_string() {
        false
    } else {
        validate_items(array(input)?, &mut catalog)?
    };
    if let Some(tools) = non_null(&body, "tools") {
        if catalog.additional_tool_batches != 0 {
            return Err(ProxyError::invalid(
                "additional_tools cannot be combined with top-level tools",
            ));
        }
        validate_tools(array(tools)?, ToolList::Request, &mut catalog)?;
    }
    validate_tool_choice(&body, &catalog)?;
    validate_controls(&body)?;
    let include = non_null(&body, "include")
        .map(array)
        .transpose()?
        .unwrap_or_default();
    if include
        .iter()
        .any(|item| item.as_str() != Some("reasoning.encrypted_content"))
    {
        return Err(ProxyError::invalid("Unsupported include value"));
    }
    let max_output_tokens = non_null(&body, "max_output_tokens")
        .map(|value| {
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| ProxyError::invalid("max_output_tokens must be a positive integer"))
        })
        .transpose()?;
    let encrypted_reasoning = !include.is_empty();
    let additional_tool_batches = catalog.additional_tool_batches;
    let uses_hosted_web_search = catalog.hosted_search || hosted_search_history;
    Ok(GenerationRequest {
        purpose: RequestPurpose::Conversation,
        transcript: Some(NativeRequest {
            body,
            encrypted_reasoning,
            uses_hosted_web_search,
            additional_tool_batches,
        }),
        model,
        system: String::new(),
        messages: Vec::new(),
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        parallel_tools: false,
        stream,
        effort: None,
        thinking: false,
        max_output_tokens,
        output_format: None,
        compact: false,
    })
}

/// Validate one in-band declaration batch. Keep its position and identity until
/// the resolved route determines whether the request can use full Responses.
fn validate_additional_tools<'a>(
    item: &'a Map<String, Value>,
    catalog: &mut Catalog<'a>,
) -> Result<(), ProxyError> {
    allowed_fields(item, &["type", "id", "role", "tools"])?;
    if string(item, "role")? != "developer" {
        return Err(ProxyError::invalid(
            "additional_tools requires the developer role",
        ));
    }
    let tools = item
        .get("tools")
        .ok_or_else(|| ProxyError::invalid("Missing additional tools"))?;
    let tools = array(tools)?;
    // A split catalog has the same top-level and flattened limits as a single list.
    catalog.additional_tool_batches += 1;
    catalog.additional_entries += tools.len();
    if catalog.additional_entries > MAX_ITEMS {
        return Err(ProxyError::invalid("Tool catalog exceeds 4096 entries"));
    }
    validate_tools(tools, ToolList::Request, catalog)
}

fn validate_controls(body: &Map<String, Value>) -> Result<(), ProxyError> {
    if let Some(reasoning) = non_null(body, "reasoning") {
        let reasoning = fields(reasoning, &["effort", "summary", "context"])?;
        choice(reasoning, "context", &["all_turns", "current_turn"])?;
        if let Some(effort) = optional_string(reasoning, "effort")? {
            effort.parse::<ReasoningEffort>()?;
        }
        choice(reasoning, "summary", &["auto", "concise", "detailed"])?;
    }
    if let Some(text) = non_null(body, "text") {
        let text = fields(text, &["format", "verbosity"])?;
        choice(text, "verbosity", &["low", "medium", "high"])?;
        if let Some(format) = non_null(text, "format") {
            match format.get("type").and_then(Value::as_str) {
                Some("text") => {
                    fields(format, &["type"])?;
                }
                Some("json_schema") => {
                    let format =
                        fields(format, &["type", "name", "description", "schema", "strict"])?;
                    required_string(format, "name")?;
                    optional_string(format, "description")?;
                    boolean(format, "strict")?;
                    if !format.get("schema").is_some_and(Value::is_object) {
                        return Err(ProxyError::invalid(
                            "Structured output requires a schema object",
                        ));
                    }
                }
                _ => return Err(ProxyError::invalid("Unsupported text format")),
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallKind {
    Function,
    Custom,
    Search,
}

struct Call<'a> {
    kind: CallKind,
    name: Option<&'a str>,
    namespace: &'a str,
    completed: bool,
}

fn validate_items<'a>(items: &'a [Value], catalog: &mut Catalog<'a>) -> Result<bool, ProxyError> {
    let mut item_ids = HashSet::new();
    let mut calls = HashMap::new();
    let mut hosted_search = false;
    for item in items {
        let object = object(item)?;
        let id = optional_string(object, "id")?;
        if let Some(id) = id
            && (!super::valid_identifier(id) || !item_ids.insert(id))
        {
            return Err(ProxyError::invalid("Invalid or duplicate item ID"));
        }
        choice(object, "status", &["completed"])?;
        match object.get("type") {
            None => hosted_search |= validate_message(object)?,
            Some(value) => match value.as_str() {
                Some("message") => hosted_search |= validate_message(object)?,
                Some("additional_tools") => validate_additional_tools(object, catalog)?,
                Some("web_search_call") => {
                    allowed_fields(object, &["type", "id", "status", "action"])?;
                    if non_null(object, "action").is_some_and(|action| !valid_action(action)) {
                        return Err(ProxyError::invalid("Invalid web search action"));
                    }
                    hosted_search = true;
                }
                Some("function_call") => register_call(object, CallKind::Function, &mut calls)?,
                Some("custom_tool_call") => register_call(object, CallKind::Custom, &mut calls)?,
                Some("tool_search_call") => register_call(object, CallKind::Search, &mut calls)?,
                Some("function_call_output") => {
                    validate_result(object, CallKind::Function, &mut calls)?
                }
                Some("custom_tool_call_output") => {
                    validate_result(object, CallKind::Custom, &mut calls)?
                }
                Some("tool_search_output") => {
                    validate_result(object, CallKind::Search, &mut calls)?
                }
                Some("reasoning") => validate_reasoning(object, id)?,
                Some(
                    "compaction_trigger" | "compaction" | "compaction_summary"
                    | "context_compaction",
                ) => {
                    return Err(ProxyError::invalid("Native compaction is not supported")
                        .with_code("unsupported_compaction"));
                }
                _ => return Err(ProxyError::invalid("Unsupported input item type")),
            },
        }
    }
    Ok(hosted_search)
}

fn validate_message(item: &Map<String, Value>) -> Result<bool, ProxyError> {
    allowed_fields(item, &["type", "id", "role", "content", "phase", "status"])?;
    let assistant = match required_string(item, "role")? {
        "assistant" => true,
        "system" | "developer" | "user" => false,
        _ => return Err(ProxyError::invalid("Unsupported message role")),
    };
    if choice(
        item,
        "phase",
        &["commentary", "partial_answer", "final_answer"],
    )?
    .is_some()
        && !assistant
    {
        return Err(ProxyError::invalid(
            "Message phase requires the assistant role",
        ));
    }
    let content = item
        .get("content")
        .ok_or_else(|| ProxyError::invalid("Missing message content"))?;
    let mut hosted_search = false;
    if !content.is_string() {
        for part in array(content)? {
            let part = object(part)?;
            match required_string(part, "type")? {
                "input_text" if !assistant => validate_input_text(part)?,
                "output_text" if assistant => {
                    allowed_fields(part, &["type", "text", "annotations", "logprobs"])?;
                    if let Some(value) = non_null(part, "logprobs")
                        && !array(value)?.is_empty()
                    {
                        return Err(ProxyError::invalid("Historical logprobs are unsupported"));
                    }
                    if let Some(value) = non_null(part, "annotations") {
                        let annotations = array(value)?;
                        if !annotations.iter().all(valid_citation) {
                            return Err(ProxyError::invalid("Invalid historical URL citation"));
                        }
                        hosted_search |= !annotations.is_empty();
                    }
                    string(part, "text")?;
                }
                "refusal" if assistant => {
                    allowed_fields(part, &["type", "refusal"])?;
                    string(part, "refusal")?;
                }
                _ => return Err(ProxyError::invalid("Unsupported message content for role")),
            }
        }
    }
    Ok(hosted_search)
}

fn validate_input_text(part: &Map<String, Value>) -> Result<(), ProxyError> {
    allowed_fields(part, &["type", "text"])?;
    string(part, "text")?;
    Ok(())
}

fn register_call<'a>(
    item: &'a Map<String, Value>,
    kind: CallKind,
    calls: &mut HashMap<&'a str, Call<'a>>,
) -> Result<(), ProxyError> {
    let (name, namespace) = match kind {
        CallKind::Search => {
            allowed_fields(
                item,
                &["type", "id", "call_id", "status", "execution", "arguments"],
            )?;
            validate_client_execution(item)?;
            let arguments = item
                .get("arguments")
                .ok_or_else(|| ProxyError::invalid("Tool search requires arguments"))?;
            let arguments = fields(arguments, &["query", "limit"])?;
            let query = string(arguments, "query")?;
            if query.len() > MAX_TOOL_INPUT || query.trim().is_empty() {
                return Err(ProxyError::invalid(
                    "Tool search requires a nonblank query of at most 1 MiB",
                ));
            }
            if non_null(arguments, "limit").is_some_and(|limit| limit.as_u64().is_none()) {
                return Err(ProxyError::invalid(
                    "Tool search limit must be an unsigned integer",
                ));
            }
            (None, DEFAULT_NAMESPACE)
        }
        CallKind::Function | CallKind::Custom => {
            let field = if kind == CallKind::Function {
                "arguments"
            } else {
                "input"
            };
            allowed_fields(
                item,
                &[
                    "type",
                    "id",
                    "call_id",
                    "name",
                    "namespace",
                    field,
                    "status",
                ],
            )?;
            let raw = required_string(item, field)?;
            if raw.len() > MAX_TOOL_INPUT {
                return Err(ProxyError::invalid("Tool input exceeds 1 MiB"));
            }
            if kind == CallKind::Function
                && !serde_json::from_str::<Value>(raw).is_ok_and(|value| value.is_object())
            {
                return Err(ProxyError::invalid(
                    "Function arguments must be a JSON object",
                ));
            }
            (
                Some(tool_name(item)?),
                namespace(item)?.unwrap_or(DEFAULT_NAMESPACE),
            )
        }
    };
    if calls
        .insert(
            checked_id(item, "call_id")?,
            Call {
                kind,
                name,
                namespace,
                completed: false,
            },
        )
        .is_some()
    {
        return Err(ProxyError::invalid("Duplicate tool call ID"));
    }
    Ok(())
}

fn validate_result(
    item: &Map<String, Value>,
    kind: CallKind,
    calls: &mut HashMap<&str, Call<'_>>,
) -> Result<(), ProxyError> {
    let call_id = checked_id(item, "call_id")?;
    let call = calls
        .get_mut(call_id)
        .filter(|entry| entry.kind == kind && !entry.completed)
        .ok_or_else(|| ProxyError::invalid("Tool output does not match a prior call"))?;
    match kind {
        CallKind::Search => {
            allowed_fields(
                item,
                &["type", "id", "call_id", "status", "execution", "tools"],
            )?;
            validate_client_execution(item)?;
            if required_string(item, "status")? != "completed" {
                return Err(ProxyError::invalid("Tool search output must be completed"));
            }
            let tools = item
                .get("tools")
                .ok_or_else(|| ProxyError::invalid("Tool search output requires tools"))?;
            validate_tools(
                array(tools)?,
                ToolList::SearchResult,
                &mut Catalog::default(),
            )?;
        }
        CallKind::Function | CallKind::Custom => {
            let allowed: &[&str] = if kind == CallKind::Function {
                &[
                    "type",
                    "id",
                    "call_id",
                    "name",
                    "namespace",
                    "output",
                    "status",
                ]
            } else {
                &["type", "id", "call_id", "name", "output", "status"]
            };
            allowed_fields(item, allowed)?;
            if optional_string(item, "name")?.is_some_and(|name| Some(name) != call.name)
                || namespace(item)?.is_some_and(|namespace| namespace != call.namespace)
            {
                return Err(ProxyError::invalid(
                    "Tool output does not match a prior call",
                ));
            }
            let output = item
                .get("output")
                .ok_or_else(|| ProxyError::invalid("Tool result requires output"))?;
            if !output.is_string() {
                for part in array(output)? {
                    let part = object(part)?;
                    if required_string(part, "type")? != "input_text" {
                        return Err(ProxyError::invalid("Unsupported tool output content"));
                    }
                    validate_input_text(part)?;
                }
            }
        }
    }
    call.completed = true;
    Ok(())
}

fn validate_reasoning(item: &Map<String, Value>, id: Option<&str>) -> Result<(), ProxyError> {
    allowed_fields(
        item,
        &[
            "type",
            "id",
            "summary",
            "encrypted_content",
            "content",
            "status",
        ],
    )?;
    if non_null(item, "content").is_some() {
        return Err(ProxyError::invalid(
            "Plain private reasoning is unsupported",
        ));
    }
    if let Some(parts) = item.get("summary") {
        for part in array(parts)? {
            let part = fields(part, &["type", "text"])?;
            if required_string(part, "type")? != "summary_text" {
                return Err(ProxyError::invalid("Unsupported reasoning summary part"));
            }
            string(part, "text")?;
        }
    }
    if let Some(signature) = optional_string(item, "encrypted_content")?
        && (id.is_none() || !valid_reasoning_envelope(signature))
    {
        return Err(ProxyError::invalid("Invalid reasoning envelope"));
    }
    Ok(())
}

fn valid_reasoning_envelope(signature: &str) -> bool {
    if signature.len() > MAX_REASONING_ENVELOPE {
        return false;
    }
    // Recognize the signer wire shape without allocating or decoding ciphertext here.
    signature
        .strip_prefix("llmp:codex:v1:")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(payload, tag)| tag.len() == 43 && base64url(payload) && base64url(tag))
}

fn base64url(value: &str) -> bool {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let Some(last) = value
        .as_bytes()
        .last()
        .and_then(|b| ALPHABET.iter().position(|c| c == b))
    else {
        return false;
    };
    let tail_bits = match value.len() % 4 {
        0 => 0,
        2 => 4,
        3 => 2,
        _ => return false,
    };
    last.trailing_zeros() >= tail_bits
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolList {
    Request,
    SearchResult,
}

#[derive(Default)]
struct Catalog<'a> {
    tools: HashMap<(&'a str, &'a str), CallKind>,
    search: bool,
    hosted_search: bool,
    additional_tool_batches: usize,
    additional_entries: usize,
}

fn validate_tools<'a>(
    tools: &'a [Value],
    list: ToolList,
    catalog: &mut Catalog<'a>,
) -> Result<(), ProxyError> {
    for tool in tools {
        let tool = object(tool)?;
        match required_string(tool, "type")? {
            "namespace" => {
                allowed_fields(tool, &["type", "name", "description", "tools"])?;
                let namespace = tool_name(tool)?;
                string(tool, "description")?;
                // A namespace is a grouping, not a declaration identity. Codex
                // can extend it in another group or incremental batch. Check
                // each (namespace, tool name) below, without merging wire JSON.
                let children = tool
                    .get("tools")
                    .ok_or_else(|| ProxyError::invalid("Namespace requires tools"))?;
                for child in array(children)? {
                    register_tool(object(child)?, namespace, list, catalog)?;
                }
            }
            "tool_search" if list == ToolList::Request => {
                allowed_fields(tool, &["type", "execution", "description", "parameters"])?;
                validate_client_execution(tool)?;
                string(tool, "description")?;
                if !tool.get("parameters").is_some_and(Value::is_object) {
                    return Err(ProxyError::invalid("Tool search requires a schema object"));
                }
                if catalog.search {
                    return Err(ProxyError::invalid("Conflicting tool declarations"));
                }
                catalog.search = true;
            }
            "web_search" if list == ToolList::Request => {
                if catalog.hosted_search {
                    return Err(ProxyError::invalid("Conflicting web search declarations"));
                }
                validate_hosted_search(tool)?;
                catalog.hosted_search = true;
            }
            "custom" if list == ToolList::SearchResult => {
                return Err(ProxyError::invalid(
                    "Search result custom tool requires a namespace",
                ));
            }
            _ => register_tool(tool, DEFAULT_NAMESPACE, list, catalog)?,
        }
    }
    Ok(())
}

fn validate_hosted_search(tool: &Map<String, Value>) -> Result<(), ProxyError> {
    allowed_fields(
        tool,
        &[
            "type",
            "external_web_access",
            "indexed_web_access",
            "filters",
            "user_location",
            "search_context_size",
            "search_content_types",
        ],
    )?;
    boolean(tool, "external_web_access")?;
    boolean(tool, "indexed_web_access")?;
    choice(tool, "search_context_size", &["low", "medium", "high"])?;
    if let Some(filters) = non_null(tool, "filters") {
        let filters = fields(filters, &["allowed_domains"])?;
        if let Some(domains) = non_null(filters, "allowed_domains") {
            validate_search_strings(domains, 128)?;
        }
    }
    if let Some(location) = non_null(tool, "user_location") {
        let location = fields(location, &["type", "country", "region", "city", "timezone"])?;
        if string(location, "type")? != "approximate" {
            return Err(ProxyError::invalid("Unsupported web search location type"));
        }
        for key in ["country", "region", "city", "timezone"] {
            if non_null(location, key).is_some_and(|value| !valid_search_string(value)) {
                return Err(ProxyError::invalid("Invalid web search location"));
            }
        }
    }
    if let Some(types) = non_null(tool, "search_content_types") {
        validate_search_strings(types, 16)?;
    }
    Ok(())
}

fn validate_search_strings(value: &Value, limit: usize) -> Result<(), ProxyError> {
    let values = array(value)?;
    if values.len() > limit || !values.iter().all(valid_search_string) {
        return Err(ProxyError::invalid("Invalid web search string list"));
    }
    Ok(())
}

fn register_tool<'a>(
    tool: &'a Map<String, Value>,
    namespace: &'a str,
    list: ToolList,
    catalog: &mut Catalog<'a>,
) -> Result<(), ProxyError> {
    let kind = match required_string(tool, "type")? {
        "function" => {
            allowed_fields(
                tool,
                &[
                    "type",
                    "name",
                    "description",
                    "parameters",
                    "strict",
                    "defer_loading",
                ],
            )?;
            boolean(tool, "strict")?;
            if non_null(tool, "parameters").is_some_and(|value| !value.is_object()) {
                return Err(ProxyError::invalid(
                    "Function parameters must be a schema object",
                ));
            }
            CallKind::Function
        }
        "custom" => {
            allowed_fields(
                tool,
                &["type", "name", "description", "format", "defer_loading"],
            )?;
            validate_custom_format(tool)?;
            CallKind::Custom
        }
        _ => return Err(ProxyError::invalid("Unsupported tool declaration type")),
    };
    let deferred = boolean(tool, "defer_loading")?;
    if list == ToolList::SearchResult && deferred != Some(true) {
        return Err(ProxyError::invalid("Search result tool must defer loading"));
    }
    optional_string(tool, "description")?;
    let name = tool_name(tool)?;
    if catalog.tools.len() >= MAX_ITEMS {
        return Err(ProxyError::invalid(
            "Tool catalog exceeds 4096 declarations",
        ));
    }
    if catalog.tools.insert((namespace, name), kind).is_some() {
        return Err(ProxyError::invalid("Conflicting tool declarations"));
    }
    Ok(())
}

fn validate_custom_format(tool: &Map<String, Value>) -> Result<(), ProxyError> {
    if let Some(format) = non_null(tool, "format") {
        let format = object(format)?;
        match required_string(format, "type")? {
            "text" => allowed_fields(format, &["type"])?,
            "grammar" => {
                allowed_fields(format, &["type", "syntax", "definition"])?;
                choice(format, "syntax", &["lark", "regex"])?
                    .ok_or_else(|| ProxyError::invalid("Missing grammar syntax"))?;
                if required_string(format, "definition")?.len() > MAX_TOOL_INPUT {
                    return Err(ProxyError::invalid("Tool grammar exceeds 1 MiB"));
                }
            }
            _ => return Err(ProxyError::invalid("Unsupported custom tool format")),
        }
    }
    Ok(())
}

fn validate_tool_choice(
    body: &Map<String, Value>,
    catalog: &Catalog<'_>,
) -> Result<(), ProxyError> {
    let Some(choice) = non_null(body, "tool_choice") else {
        return Ok(());
    };
    if let Some(choice) = choice.as_str() {
        return match choice {
            "auto" | "none" => Ok(()),
            "required" if !catalog.tools.is_empty() || catalog.search || catalog.hosted_search => {
                Ok(())
            }
            "required" => Err(ProxyError::invalid(
                "Required tool choice needs at least one tool",
            )),
            _ => Err(ProxyError::invalid("Unsupported tool choice")),
        };
    }
    let choice = fields(choice, &["type", "name"])?;
    let name = tool_name(choice)?;
    let kind = match required_string(choice, "type")? {
        "function" => Some(CallKind::Function),
        "custom" => Some(CallKind::Custom),
        _ => None,
    };
    if kind.is_some() && catalog.tools.get(&(DEFAULT_NAMESPACE, name)).copied() == kind {
        return Ok(());
    }
    Err(ProxyError::invalid(
        "Tool choice does not match a declaration",
    ))
}

fn validate_client_execution(object: &Map<String, Value>) -> Result<(), ProxyError> {
    if required_string(object, "execution")? != "client" {
        return Err(ProxyError::invalid("Only client tool search is supported"));
    }
    Ok(())
}

fn object(value: &Value) -> Result<&Map<String, Value>, ProxyError> {
    value
        .as_object()
        .ok_or_else(|| ProxyError::invalid("Expected a JSON object"))
}

fn fields<'a>(value: &'a Value, supported: &[&str]) -> Result<&'a Map<String, Value>, ProxyError> {
    let object = object(value)?;
    allowed_fields(object, supported)?;
    Ok(object)
}

fn allowed_fields(object: &Map<String, Value>, supported: &[&str]) -> Result<(), ProxyError> {
    if object.keys().any(|key| !supported.contains(&key.as_str())) {
        return Err(ProxyError::invalid("Request contains an unsupported field")
            .with_code("unsupported_parameter"));
    }
    Ok(())
}

fn array(value: &Value) -> Result<&[Value], ProxyError> {
    value
        .as_array()
        .filter(|v| v.len() <= MAX_ITEMS)
        .map(Vec::as_slice)
        .ok_or_else(|| ProxyError::invalid("Expected an array with at most 4096 entries"))
}

fn non_null<'a>(object: &'a Map<String, Value>, field: &str) -> Option<&'a Value> {
    object.get(field).filter(|value| !value.is_null())
}

fn optional_string<'a>(
    object: &'a Map<String, Value>,
    field: &str,
) -> Result<Option<&'a str>, ProxyError> {
    non_null(object, field)
        .map(|_| string(object, field))
        .transpose()
}

fn boolean(object: &Map<String, Value>, field: &str) -> Result<Option<bool>, ProxyError> {
    non_null(object, field)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| ProxyError::invalid(format!("{field} must be a boolean")))
        })
        .transpose()
}

fn choice<'a>(
    object: &'a Map<String, Value>,
    field: &str,
    allowed: &[&str],
) -> Result<Option<&'a str>, ProxyError> {
    let value = optional_string(object, field)?;
    if value.is_some_and(|value| !allowed.contains(&value)) {
        return Err(ProxyError::invalid(format!("Unsupported {field} value")));
    }
    Ok(value)
}

fn string<'a>(object: &'a Map<String, Value>, field: &str) -> Result<&'a str, ProxyError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| ProxyError::invalid(format!("{field} must be a string")))
}

fn required_string<'a>(object: &'a Map<String, Value>, field: &str) -> Result<&'a str, ProxyError> {
    let value = string(object, field)?;
    if value.is_empty() {
        return Err(ProxyError::invalid(format!(
            "{field} must be a nonempty string"
        )));
    }
    Ok(value)
}

fn checked_id<'a>(object: &'a Map<String, Value>, field: &str) -> Result<&'a str, ProxyError> {
    let id = required_string(object, field)?;
    if !super::valid_identifier(id) {
        return Err(ProxyError::invalid("Invalid item or call identifier"));
    }
    Ok(id)
}

fn tool_name(object: &Map<String, Value>) -> Result<&str, ProxyError> {
    let name = required_string(object, "name")?;
    validate_tool_name(name)?;
    Ok(name)
}

fn namespace(object: &Map<String, Value>) -> Result<Option<&str>, ProxyError> {
    match optional_string(object, "namespace")? {
        None => Ok(None),
        Some("") => Ok(Some(DEFAULT_NAMESPACE)),
        Some(namespace) => {
            validate_tool_name(namespace)?;
            Ok(Some(namespace))
        }
    }
}

fn validate_tool_name(name: &str) -> Result<(), ProxyError> {
    if name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(ProxyError::invalid("Invalid tool name or namespace"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn with_input(input: Value) -> Value {
        json!({"model": "gpt-test", "input": input})
    }

    fn reason_envelope() -> String {
        format!("llmp:codex:v1:e30.{}", "A".repeat(43))
    }

    #[test]
    fn native_body_is_preserved_without_neutral_translation() {
        let body = json!({
            "model": "gpt-test", "input": "hello", "instructions": "be brief",
            "stream": true, "store": false, "parallel_tool_calls": true,
            "prompt_cache_key": "thread-test", "client_metadata": {"tag": "client-test"},
            "reasoning": {"effort": "high", "summary": "detailed"},
            "text": {"verbosity": "low", "format": {
                "type": "json_schema", "name": "answer", "strict": true,
                "schema": {"type": "object", "properties": {"answer": {"type": "string"}}}
            }},
            "tools": [{"type": "function", "name": "lookup", "strict": false,
                "parameters": {"type": "object", "additionalProperties": true}}],
            "tool_choice": {"type": "function", "name": "lookup"},
            "max_output_tokens": 77, "service_tier": "priority"
        });
        let request = decode(body.clone()).unwrap();
        let native = request.transcript.unwrap();
        assert_eq!(Value::Object(native.body), body);
        assert!(!native.encrypted_reasoning);
        assert_eq!(request.model, "gpt-test");
        assert!(request.stream);
        assert_eq!(request.max_output_tokens, Some(77));
        assert!(
            request.messages.is_empty() && request.tools.is_empty() && request.system.is_empty()
        );
        assert_eq!(request.tool_choice, ToolChoice::Auto);
        assert!(!request.parallel_tools && !request.thinking && !request.compact);
        assert!(request.effort.is_none() && request.output_format.is_none());
    }

    #[test]
    fn preserves_one_request_scoped_tools_prefix_until_route_selection() {
        let tools = json!([
            {"type":"namespace", "name":"functions", "description":"", "tools":[
                {"type":"custom", "name":"exec", "description":"Run code", "format":{
                    "type":"grammar", "syntax":"lark", "definition":"start: TEXT\n"}},
                {"type":"function", "name":"wait", "strict":false, "parameters":{"type":"object"}}
            ]},
            {"type":"tool_search", "execution":"client", "description":"Discover tools",
                "parameters":{"type":"object"}},
            {"type":"web_search", "external_web_access":false}
        ]);
        let history = json!([
            {"type":"message", "role":"developer", "content":[
                {"type":"input_text", "text":"instructions"}
            ]},
            {"type":"custom_tool_call", "id":"ctc_fixture", "call_id":"call_fixture",
                "name":"exec", "namespace":"functions", "input":"text('fixture');\n"},
            {"type":"custom_tool_call_output", "call_id":"call_fixture", "output":[
                {"type":"input_text", "text":"fixture"}
            ]}
        ]);
        let mut input = vec![
            json!({"type":"additional_tools", "id":"at_fixture", "role":"developer", "tools":tools}),
        ];
        input.extend(history.as_array().unwrap().iter().cloned());
        let reasoning = json!({"effort":"low", "summary":"auto", "context":"all_turns"});
        let request = decode(json!({
            "model":"fixture-model", "input":input, "reasoning":reasoning,
            "tool_choice":"required", "parallel_tool_calls":false
        }))
        .unwrap();
        let native = request.transcript.unwrap();
        assert_eq!(native.additional_tool_batches, 1);
        assert!(native.body.get("tools").is_none());
        assert_eq!(native.body["input"], Value::Array(input));
        assert_eq!(native.body["reasoning"], reasoning);
        assert!(native.uses_hosted_web_search);
    }

    #[test]
    fn rejects_ambiguous_or_private_tools_prefixes() {
        let prefix =
            json!({"type":"additional_tools", "id":"at_fixture", "role":"developer", "tools":[]});
        for input in [
            json!([prefix, prefix]),
            json!([{"role":"user", "id":"at_fixture", "content":"hello"}, prefix]),
            json!([prefix, {"type":"message", "id":"at_fixture", "role":"user", "content":"hello"}]),
        ] {
            assert!(decode(with_input(input)).is_err());
        }
        for (key, value) in [
            ("role", json!("assistant")),
            ("id", json!("invalid id")),
            ("tools", json!({})),
            ("encrypted_content", json!("opaque")),
            ("status", json!("completed")),
            (
                "tools",
                json!([{"type":"function", "name":"f", "encrypted_content":"opaque"}]),
            ),
            (
                "tools",
                json!([{"type":"function", "name":"f"}, {"type":"function", "name":"f"}]),
            ),
            (
                "tools",
                json!([{"type":"namespace", "name":"functions", "description":"", "tools":[
                    {"type":"namespace", "name":"nested", "tools":[]}
                ]}]),
            ),
        ] {
            let mut invalid = prefix.clone();
            invalid[key] = value;
            assert!(decode(with_input(json!([invalid]))).is_err());
        }
        for tools in [json!([]), json!([{"type":"function", "name":"conflict"}])] {
            let mut body = with_input(json!([prefix]));
            body["tools"] = tools;
            assert!(decode(body).is_err());
        }
        let mut oversized_input = vec![json!({"role":"user", "content":"hello"}); MAX_ITEMS];
        oversized_input.insert(0, prefix);
        assert!(decode(with_input(json!(oversized_input))).is_err());
        let mut invalid = with_input(json!("hello"));
        invalid["reasoning"] = json!({"context":"unknown"});
        assert!(decode(invalid).is_err());
    }

    fn batch(tools: Value) -> Value {
        json!({"type":"additional_tools", "role":"developer", "tools":tools})
    }

    #[test]
    fn namespace_containers_can_repeat_for_disjoint_tool_declarations() {
        let first = json!({"type":"namespace", "name":"functions", "description":"First",
            "tools":[{"type":"function", "name":"read", "parameters":{"type":"object"}}]});
        let second = json!({"type":"namespace", "name":"functions", "description":"Second",
            "tools":[{"type":"custom", "name":"patch", "format":{"type":"text"}}]});
        for body in [
            json!({"model":"fixture", "input":"test", "tools":[first, second]}),
            with_input(json!([batch(json!([first, second]))])),
            with_input(
                json!([batch(json!([first])), {"role":"user","content":"test"}, batch(json!([second]))]),
            ),
        ] {
            let expected = body.clone();
            let native = decode(body).unwrap().transcript.unwrap();
            assert_eq!(native.body["input"], expected["input"]);
            assert_eq!(native.body.get("tools"), expected.get("tools"));
        }
    }

    #[test]
    fn incremental_batches_share_tool_choice_and_conflict_checks() {
        let function = batch(json!([{"type":"function", "name":"find"}]));
        let custom = batch(json!([{"type":"custom", "name":"edit"}]));
        let namespace = batch(json!([{
            "type":"namespace", "name":"functions", "description":"",
            "tools":[{"type":"custom", "name":"find"}]
        }]));
        let mut body = with_input(json!([function, custom]));
        for (kind, name) in [("function", "find"), ("custom", "edit")] {
            body["tool_choice"] = json!({"type":kind, "name":name});
            assert_eq!(
                decode(body.clone())
                    .unwrap()
                    .transcript
                    .unwrap()
                    .additional_tool_batches,
                2
            );
        }
        body["tool_choice"] = json!({"type":"function", "name":"edit"});
        assert!(decode(body).is_err());
        assert!(decode(with_input(json!([function, namespace]))).is_err());
        for duplicate in [
            function,
            namespace,
            batch(json!([{"type":"web_search"}])),
            batch(json!([{
                "type":"tool_search", "execution":"client", "description":"", "parameters":{}
            }])),
        ] {
            let input = json!([duplicate, {"role":"user", "content":"test"}, duplicate]);
            assert!(decode(with_input(input)).is_err());
        }
    }

    #[test]
    fn incremental_catalog_limits_apply_across_batches_and_namespaces() {
        let tools: Vec<_> = (0..MAX_ITEMS)
            .map(|index| json!({"type":"function", "name":format!("f{index}")}))
            .collect();
        let flat = batch(json!(tools));
        let nested = batch(json!([{
            "type":"namespace", "name":"ns", "description":"", "tools":tools
        }]));
        let search = batch(json!([{"type":"web_search"}]));
        let extra = batch(json!([{"type":"function", "name":"extra"}]));
        assert!(decode(with_input(json!([flat]))).is_ok());
        assert!(decode(with_input(json!([flat, search]))).is_err());
        assert!(decode(with_input(json!([nested, extra]))).is_err());
    }

    #[test]
    fn deferred_search_and_ordered_typed_history_are_preserved() {
        let function = json!({"type": "function", "name": "lookup", "description": "Lookup",
            "strict": false, "defer_loading": true, "parameters": {"type": "object"}});
        let custom = json!({"type": "custom", "name": "apply_patch", "description": "Patch",
            "defer_loading": true, "format": {"type": "grammar", "syntax": "lark", "definition": "start: TEXT"}});
        let body = json!({
            "model": "gpt-test",
            "input": [
                {"role": "user", "content": [{"type": "input_text", "text": "hello"}]},
                {"type": "message", "role": "assistant", "phase": "partial_answer",
                    "content": [{"type": "output_text", "text": "searching", "annotations": [], "logprobs": null}]},
                {"type": "tool_search_call", "call_id": "s", "execution": "client", "arguments": {"query": "lookup", "limit": 2}},
                {"type": "tool_search_output", "id": "tso_s", "call_id": "s", "execution": "client",
                    "status": "completed", "tools": [{"type": "namespace", "name": "mcp__fixture", "description": "", "tools": [function, custom]}]},
                {"type": "function_call", "call_id": "f", "namespace": "mcp__fixture", "name": "lookup", "arguments": "{ \"key\": 42 }"},
                {"type": "custom_tool_call", "call_id": "c", "namespace": "mcp__fixture", "name": "apply_patch", "input": "patch\n"},
                {"type": "custom_tool_call_output", "call_id": "c", "name": "apply_patch", "output": "applied\n"},
                {"type": "function_call_output", "call_id": "f", "namespace": "mcp__fixture", "name": "lookup",
                    "output": [{"type": "input_text", "text": " result\n"}]},
                {"type": "reasoning", "id": "rs_0", "summary": [{"type": "summary_text", "text": "thought"}],
                    "content": null, "encrypted_content": reason_envelope()}
            ],
            "tools": [{"type": "tool_search", "execution": "client", "description": "Find tools", "parameters": {"type": "object"}},
                {"type": "namespace", "name": "mcp__fixture", "description": "Fixture tools", "tools": [function, custom]}],
            "include": ["reasoning.encrypted_content"], "service_tier": "ultrafast"
        });
        let native = decode(body.clone()).unwrap().transcript.unwrap();
        assert!(native.encrypted_reasoning);
        assert_eq!(Value::Object(native.body), body);
    }

    #[test]
    fn preserves_hosted_search_declarations_and_public_history() {
        let body = json!({
            "model": "gpt-test", "tool_choice": "required",
            "tools": [{"type": "web_search", "external_web_access": true, "indexed_web_access": true,
                "filters": {"allowed_domains": ["example.invalid"]}, "search_context_size": "high",
                "user_location": {"type": "approximate", "country": "US"}, "search_content_types": ["text"]}],
            "input": [
                {"type": "web_search_call", "id": "ws_123", "status": "completed",
                    "action": {"type": "find_in_page", "url": "https://example.invalid", "pattern": "a"}},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text",
                    "text": "A source", "annotations": [{"type": "url_citation", "start_index": 2,
                        "end_index": 8, "url": "https://example.invalid", "title": "Fixture"}]}]}
            ]
        });
        let native = decode(body.clone()).unwrap().transcript.unwrap();
        assert!(native.uses_hosted_web_search);
        assert_eq!(Value::Object(native.body), body);
        for item in body["input"].as_array().unwrap() {
            let history_only = decode(with_input(json!([item]))).unwrap();
            assert!(history_only.transcript.unwrap().uses_hosted_web_search);
        }
    }

    #[test]
    fn rejects_invalid_or_private_hosted_search_fields() {
        for tools in [
            json!([{"type": "web_search"}, {"type": "web_search"}]),
            json!([{"type": "web_search", "external_web_access": "false"}]),
            json!([{"type": "web_search", "filters": {"allowed_domains": "example.invalid"}}]),
            json!([{"type": "web_search", "user_location": {"type": "precise"}}]),
        ] {
            let mut body = with_input(json!("hello"));
            body["tools"] = tools;
            assert!(decode(body).is_err());
        }
        for item in [
            json!({"type": "web_search_call", "encrypted_content": "opaque"}),
            json!({"type": "web_search_call", "internal_chat_message_metadata_passthrough": null}),
            json!({"type": "web_search_call", "action": {"type": "open_page", "url": "file:///tmp/file"}}),
            json!({"type": "web_search_call", "action": {"type": "search", "private": "opaque"}}),
            json!({"type": "message", "role": "assistant", "content": [{"type": "output_text",
                "text": "A source", "annotations": [{"type": "url_citation", "title": "Fixture",
                "url": "https://user:password@example.invalid", "start_index": 2, "end_index": 8}]}]}),
        ] {
            assert!(decode(with_input(json!([item]))).is_err());
        }
    }

    #[test]
    fn routing_relevant_fields_are_bounded_and_typed() {
        let mut body = with_input(json!("ping"));
        for model in [
            json!(""),
            json!("bad\nmodel"),
            json!("x".repeat(MAX_MODEL_ID + 1)),
            json!(7),
        ] {
            body["model"] = model;
            assert!(decode(body.clone()).is_err());
        }
        body["model"] = json!("x".repeat(MAX_MODEL_ID));
        for tier in [
            json!("auto"),
            json!("default"),
            json!("Priority"),
            json!(null),
            json!(true),
        ] {
            body["service_tier"] = tier;
            assert!(decode(body.clone()).is_err());
        }
        body["service_tier"] = json!("priority");
        for tokens in [
            json!(0),
            json!(-1),
            json!(1.5),
            json!("4"),
            json!(u64::from(u32::MAX) + 1),
        ] {
            body["max_output_tokens"] = tokens;
            assert!(decode(body.clone()).is_err());
        }
        body["max_output_tokens"] = json!(null);
        assert!(decode(body).unwrap().max_output_tokens.is_none());
    }

    #[test]
    fn rejects_stored_continuation_unknown_parameters_and_ciphertext() {
        for key in [
            "previous_response_id",
            "conversation",
            "background",
            "compaction_trigger",
            "temperature",
            "unknown_client_field",
        ] {
            let mut body = with_input(json!("ping"));
            body[key] = json!(null);
            let error = decode(body).unwrap_err();
            assert_eq!(error.code, "unsupported_parameter");
            assert!(!error.message.contains(key));
        }
        for store in [json!(true), json!("false"), json!(null)] {
            let mut body = with_input(json!("ping"));
            body["store"] = store;
            assert!(decode(body).is_err());
        }
        for item in [
            json!({"type": "item_reference", "id": "stored"}),
            json!({"type": "compaction", "encrypted_content": "ciphertext"}),
            json!({"type": "message", "role": "assistant", "content": "sample", "encrypted_content": "ciphertext"}),
            json!({"type": "function_call", "name": "f", "call_id": "1", "arguments": "{}", "encrypted_function_args": ["ciphertext"]}),
            json!({"type": "reasoning", "id": "r", "content": [], "summary": []}),
            json!({"type": "reasoning", "id": "r", "encrypted_content": "upstream-ciphertext"}),
            json!({"type": "reasoning", "encrypted_content": reason_envelope()}),
            json!({"type": "reasoning", "id": "r", "encrypted_content": "llmp:codex:v1:e30.bad"}),
        ] {
            assert!(decode(with_input(json!([item]))).is_err());
        }
    }

    #[test]
    fn rejects_duplicate_ids_and_results_without_a_matching_prior_call() {
        let function = json!({"type": "function_call", "id": "i", "call_id": "c", "namespace": "ns", "name": "f", "arguments": "{}"});
        let result = json!({"type": "function_call_output", "call_id": "c", "output": "done"});
        for items in [
            json!([result, function]),
            json!([function, result, result]),
            json!([function, {"type": "message", "id": "i", "role": "assistant", "content": "done"}]),
            json!([function, {"type": "custom_tool_call", "call_id": "c", "name": "g", "input": "raw"}]),
            json!([function, {"type": "custom_tool_call_output", "call_id": "c", "output": "done"}]),
            json!([function, {"type": "tool_search_output", "call_id": "c", "status": "completed", "execution": "client", "tools": []}]),
            json!([function, {"type": "function_call_output", "call_id": "c", "name": "f", "namespace": "other", "output": "done"}]),
        ] {
            assert!(decode(with_input(items)).is_err());
        }
    }

    #[test]
    fn rejects_malformed_client_search_and_deferred_tool_shapes() {
        let call = json!({"type": "tool_search_call", "call_id": "c", "execution": "client", "arguments": {"query": "lookup"}});
        let result = json!({"type": "tool_search_output", "call_id": "c", "status": "completed", "execution": "client", "tools": []});
        for args in [
            json!("{\"query\":\"lookup\"}"),
            json!({}),
            json!({"query": "", "limit": 1}),
            json!({"query": "lookup", "limit": "1"}),
            json!({"query": "lookup", "paths": []}),
        ] {
            let mut altered = call.clone();
            altered["arguments"] = args;
            assert!(decode(with_input(json!([altered, result]))).is_err());
        }
        for (field, value) in [
            ("execution", json!("server")),
            ("call_id", json!(null)),
            ("status", json!(null)),
            (
                "tools",
                json!([{"type": "function", "name": "find", "defer_loading": false}]),
            ),
            ("tools", json!([{"type": "web_search"}])),
            (
                "tools",
                json!([{"type": "function", "name": "find", "defer_loading": true, "output_schema": {}}]),
            ),
        ] {
            let mut altered = result.clone();
            altered[field] = value;
            assert!(decode(with_input(json!([call, altered]))).is_err());
        }
    }

    #[test]
    fn validates_namespaces_without_colliding_distinct_tool_namespaces() {
        let mut body = with_input(json!("hello"));
        body["tools"] = json!([
            {"type": "namespace", "name": "first", "description": "", "tools": [{"type": "function", "name": "lookup"}]},
            {"type": "namespace", "name": "second", "description": "", "tools": [{"type": "custom", "name": "lookup"}]}
        ]);
        assert!(decode(body.clone()).is_ok());
        body["tools"][1]["name"] = json!("first");
        assert!(decode(body).is_err());
    }

    #[test]
    fn rejects_excess_input_and_unsupported_structured_output_parts() {
        let item = json!({"role": "user", "content": "hi"});
        assert!(decode(with_input(Value::Array(vec![item; MAX_ITEMS + 1]))).is_err());
        let function =
            json!({"type": "function_call", "call_id": "c", "name": "f", "arguments": "{}"});
        for part in [
            json!({"type": "input_image", "image_url": "data:image/png;base64,AA=="}),
            json!({"type": "input_audio", "file_id": "stored"}),
            json!({"type": "encrypted_content", "encrypted_content": "ciphertext"}),
            json!({"type": "input_text", "text": "text", "file_id": "stored"}),
        ] {
            let result = json!({"type": "function_call_output", "call_id": "c", "output": [part]});
            assert!(decode(with_input(json!([function, result]))).is_err());
        }
        let oversize = json!({"type": "custom_tool_call", "call_id": "c", "name": "f", "input": "x".repeat(MAX_TOOL_INPUT + 1)});
        assert!(decode(with_input(json!([oversize]))).is_err());
    }
}
