//! Validate native item lifecycles while relaying public Responses events.
mod public;
use super::reasoning::ReasoningSigner;
use crate::adapters::responses_search::{valid_action, valid_citation};
use crate::domain::{
    error::{FailureKind, ProxyError},
    *,
};
use axum::http::HeaderMap;
use public::{frame, public_fragment};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_INDEX: usize = 4096;
const MAX_TOOL_INPUT: usize = 1024 * 1024;
const MAX_CITATIONS_PER_PART: usize = 128;

#[derive(Default)]
struct Budget {
    bytes: usize,
    parts: usize,
}

impl Budget {
    fn bytes(&mut self, bytes: usize) -> Result<(), ProxyError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_GENERATED_BYTES {
            return Err(ProxyError::protocol("Native response exceeds 16 MiB"));
        }
        Ok(())
    }

    fn parts(&mut self, count: usize) -> Result<(), ProxyError> {
        if count > MAX_INDEX - self.parts {
            return Err(ProxyError::protocol("Too many native response parts"));
        }
        self.parts += count;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Incomplete,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Added,
    Done,
    CompletedSnapshot,
    IncompleteSnapshot,
}

impl Source {
    fn phase(self, item: &Value, shape: Shape<'_>) -> Result<Phase, ProxyError> {
        let status = optional_string(item, "status")?;
        let status = if matches!(shape, Shape::HostedSearch) && status == Some("searching") {
            Some("in_progress")
        } else {
            status
        };
        match (self, status) {
            (Self::Added, None | Some("in_progress" | "completed" | "incomplete")) => {
                Ok(Phase::Open)
            }
            (Self::Done | Self::CompletedSnapshot, None | Some("completed"))
            | (Self::IncompleteSnapshot, Some("completed")) => Ok(Phase::Done),
            (Self::Done, Some("incomplete"))
            | (Self::IncompleteSnapshot, None | Some("in_progress" | "incomplete")) => {
                Ok(Phase::Incomplete)
            }
            _ => Err(ProxyError::protocol("Invalid native response item status")),
        }
    }
}

#[derive(Clone, Copy)]
enum Patch<'a> {
    Added(&'a str),
    Delta(&'a str),
    Snapshot(&'a str),
    Done(&'a str),
    Metadata,
}

impl<'a> Patch<'a> {
    fn snapshot(text: &'a str, source: Source, phase: Phase) -> Self {
        match (source, phase) {
            (Source::Added, _) => Self::Added(text),
            (_, Phase::Done) => Self::Done(text),
            _ => Self::Snapshot(text),
        }
    }
}

struct Part {
    kind: ItemDeltaKind,
    text: String,
    citations: Vec<UrlCitation>,
    done: bool,
}

impl Part {
    fn new(kind: ItemDeltaKind) -> Self {
        Self {
            kind,
            text: String::new(),
            citations: Vec::new(),
            done: false,
        }
    }

    fn apply(&mut self, patch: Patch<'_>, budget: &mut Budget) -> Result<(), ProxyError> {
        let suffix = match patch {
            Patch::Metadata => return Ok(()),
            Patch::Delta(delta) if !self.done => delta,
            Patch::Delta(_) | Patch::Added(_) if self.done => {
                return Err(ProxyError::protocol(
                    "Native response part changed after completion",
                ));
            }
            Patch::Added(full) | Patch::Snapshot(full) | Patch::Done(full) => {
                let suffix = full.strip_prefix(&self.text).ok_or_else(|| {
                    ProxyError::protocol("Native response part differs from streamed content")
                })?;
                if self.done && !suffix.is_empty() {
                    return Err(ProxyError::protocol(
                        "Native response part changed after completion",
                    ));
                }
                suffix
            }
            Patch::Delta(_) => return Err(ProxyError::protocol("Invalid native response delta")),
        };
        if matches!(self.kind, ItemDeltaKind::Function | ItemDeltaKind::Custom)
            && self.text.len().saturating_add(suffix.len()) > MAX_TOOL_INPUT
        {
            return Err(ProxyError::protocol("Native tool input exceeds 1 MiB"));
        }
        budget.bytes(suffix.len())?;
        self.text.push_str(suffix);
        self.done |= matches!(patch, Patch::Done(_));
        Ok(())
    }
}

struct Fragment<'a> {
    part: usize,
    kind: ItemDeltaKind,
    patch: Patch<'a>,
    citations: Option<Citations<'a>>,
}

enum Citations<'a> {
    Snapshot(&'a [Value]),
    Added { index: usize, value: &'a Value },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Function,
    Custom,
}

impl InputKind {
    fn delta(self) -> ItemDeltaKind {
        match self {
            Self::Function => ItemDeltaKind::Function,
            Self::Custom => ItemDeltaKind::Custom,
        }
    }

    fn field(self) -> &'static str {
        match self {
            Self::Function => "arguments",
            Self::Custom => "input",
        }
    }
}

enum Body {
    Message {
        parts: Vec<Part>,
        phase: Option<String>,
    },
    Reasoning {
        summary: Vec<Part>,
        encrypted: Option<String>,
        signature: Option<String>,
    },
    Call {
        kind: InputKind,
        call_id: String,
        name: String,
        namespace: Option<String>,
        input: Part,
    },
    Result {
        kind: InputKind,
        call_id: String,
        name: Option<String>,
        namespace: Option<String>,
        output: Option<Value>,
    },
    Search {
        call_id: String,
        arguments: Option<Value>,
    },
    HostedSearch {
        action: Option<Value>,
        progress: WebSearchProgress,
    },
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum WebSearchProgress {
    InProgress,
    Searching,
    Completed,
}

struct Item {
    id: Option<String>,
    body: Body,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Shape<'a> {
    Message {
        phase: Option<&'a str>,
    },
    Reasoning,
    Call {
        kind: InputKind,
        call_id: &'a str,
        name: &'a str,
        namespace: Option<&'a str>,
    },
    Result {
        kind: InputKind,
        call_id: &'a str,
        name: Option<&'a str>,
        namespace: Option<&'a str>,
    },
    Search {
        call_id: &'a str,
    },
    HostedSearch,
}

impl<'a> Shape<'a> {
    fn parse(item: &'a Value, allow_hosted_web_search: bool) -> Result<Self, ProxyError> {
        let kind = string(item, "type")?;
        if (kind != "reasoning" && present(item, "encrypted_content"))
            || present(item, "encrypted_function_args")
            || present(item, "internal_chat_message_metadata_passthrough")
        {
            return Err(ProxyError::protocol("Unsupported native item state"));
        }
        let shape = match kind {
            "message" => {
                if optional_string(item, "role")?.is_some_and(|role| role != "assistant") {
                    return Err(ProxyError::protocol(
                        "Native output message is not from the assistant",
                    ));
                }
                let phase = optional_string(item, "phase")?;
                if !matches!(
                    phase,
                    None | Some("commentary" | "partial_answer" | "final_answer")
                ) {
                    return Err(ProxyError::protocol("Unsupported native message phase"));
                }
                Self::Message { phase }
            }
            "reasoning" => {
                if optional_array(item, "content")?.is_some_and(|content| !content.is_empty()) {
                    return Err(ProxyError::protocol("Unsupported native reasoning content"));
                }
                Self::Reasoning
            }
            value @ ("function_call" | "custom_tool_call") => Self::Call {
                kind: if value == "function_call" {
                    InputKind::Function
                } else {
                    InputKind::Custom
                },
                call_id: identifier(item, "call_id")?,
                name: tool_identifier(item, "name", false)?
                    .ok_or_else(|| ProxyError::protocol("Missing native tool name"))?,
                namespace: tool_identifier(item, "namespace", true)?,
            },
            value @ ("function_call_output" | "custom_tool_call_output") => {
                let namespace = tool_identifier(item, "namespace", true)?;
                let kind = if value == "function_call_output" {
                    InputKind::Function
                } else {
                    if namespace.is_some() {
                        return Err(ProxyError::protocol("Custom tool result has a namespace"));
                    }
                    InputKind::Custom
                };
                Self::Result {
                    kind,
                    call_id: identifier(item, "call_id")?,
                    name: tool_identifier(item, "name", false)?,
                    namespace,
                }
            }
            "web_search_call" if allow_hosted_web_search => {
                identifier(item, "id")?;
                Self::HostedSearch
            }
            "tool_search_call" => {
                if string(item, "execution")? != "client" {
                    return Err(ProxyError::protocol("Only client tool search is supported"));
                }
                Self::Search {
                    call_id: identifier(item, "call_id")?,
                }
            }
            _ => {
                return Err(ProxyError::protocol(
                    "Unsupported native response item type",
                ));
            }
        };
        Ok(shape)
    }
}

impl Item {
    fn new(id: Option<&str>, shape: Shape<'_>, budget: &mut Budget) -> Result<Self, ProxyError> {
        budget.bytes(id.map_or(0, str::len))?;
        let body = match shape {
            Shape::Message { phase } => {
                budget.bytes(phase.map_or(0, str::len))?;
                Body::Message {
                    parts: Vec::new(),
                    phase: phase.map(str::to_owned),
                }
            }
            Shape::Reasoning => Body::Reasoning {
                summary: Vec::new(),
                encrypted: None,
                signature: None,
            },
            Shape::Call {
                kind,
                call_id,
                name,
                namespace,
            } => {
                budget.bytes(call_id.len() + name.len() + namespace.map_or(0, str::len))?;
                Body::Call {
                    kind,
                    call_id: call_id.into(),
                    name: name.into(),
                    namespace: namespace.map(str::to_owned),
                    input: Part::new(kind.delta()),
                }
            }
            Shape::Result {
                kind,
                call_id,
                name,
                namespace,
            } => {
                budget.bytes(
                    call_id.len() + name.map_or(0, str::len) + namespace.map_or(0, str::len),
                )?;
                Body::Result {
                    kind,
                    call_id: call_id.into(),
                    name: name.map(str::to_owned),
                    namespace: namespace.map(str::to_owned),
                    output: None,
                }
            }
            Shape::HostedSearch => Body::HostedSearch {
                action: None,
                progress: WebSearchProgress::InProgress,
            },
            Shape::Search { call_id } => {
                budget.bytes(call_id.len())?;
                Body::Search {
                    call_id: call_id.into(),
                    arguments: None,
                }
            }
        };
        Ok(Self {
            id: id.map(str::to_owned),
            body,
            phase: Phase::Open,
        })
    }

    fn check_identity(&self, id: Option<&str>, shape: Shape<'_>) -> Result<(), ProxyError> {
        let same = match (&self.body, shape) {
            (Body::Message { .. }, Shape::Message { .. })
            | (Body::Reasoning { .. }, Shape::Reasoning)
            | (Body::HostedSearch { .. }, Shape::HostedSearch) => true,
            (
                Body::Call {
                    kind,
                    call_id,
                    name,
                    namespace,
                    ..
                },
                Shape::Call {
                    kind: other,
                    call_id: id,
                    name: next,
                    namespace: next_namespace,
                },
            ) => {
                *kind == other
                    && call_id == id
                    && name == next
                    && namespace.as_deref() == next_namespace
            }
            (
                Body::Result { kind, call_id, .. },
                Shape::Result {
                    kind: other,
                    call_id: id,
                    ..
                },
            ) => *kind == other && call_id == id,
            (Body::Search { call_id, .. }, Shape::Search { call_id: id }) => call_id == id,
            _ => false,
        };
        if !same || id != self.id.as_deref() {
            return Err(ProxyError::protocol(
                "Native response item identity changed",
            ));
        }
        Ok(())
    }

    fn observe_metadata(
        &mut self,
        shape: Shape<'_>,
        budget: &mut Budget,
    ) -> Result<(), ProxyError> {
        let mutable = self.phase != Phase::Done;
        match (&mut self.body, shape) {
            (Body::Message { phase, .. }, Shape::Message { phase: next }) => {
                append_metadata(phase, next, mutable, budget)?;
            }
            (
                Body::Result {
                    name, namespace, ..
                },
                Shape::Result {
                    name: next,
                    namespace: next_namespace,
                    ..
                },
            ) => {
                append_metadata(name, next, mutable, budget)?;
                append_metadata(namespace, next_namespace, mutable, budget)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn part_update(
        &mut self,
        fragment: Fragment<'_>,
        budget: &mut Budget,
    ) -> Result<(), ProxyError> {
        let Fragment { part, kind, .. } = fragment;
        let state = match &mut self.body {
            Body::Message { parts, .. }
                if matches!(kind, ItemDeltaKind::Text | ItemDeltaKind::Refusal) =>
            {
                part_state(parts, part, kind, budget)?
            }
            Body::Reasoning { summary, .. } if kind == ItemDeltaKind::Summary => {
                part_state(summary, part, kind, budget)?
            }
            Body::Call { input, .. } if part == 0 => input,
            _ => {
                return Err(ProxyError::protocol(
                    "Native response part does not match its item",
                ));
            }
        };
        apply_fragment(state, fragment, budget)
    }
}

fn part_state<'a>(
    parts: &'a mut Vec<Part>,
    part: usize,
    kind: ItemDeltaKind,
    budget: &mut Budget,
) -> Result<&'a mut Part, ProxyError> {
    if part == parts.len() {
        budget.parts(1)?;
        parts.push(Part::new(kind));
    }
    parts
        .get_mut(part)
        .ok_or_else(|| ProxyError::protocol("Missing earlier native response part"))
}

fn apply_fragment(
    state: &mut Part,
    fragment: Fragment<'_>,
    budget: &mut Budget,
) -> Result<(), ProxyError> {
    let Fragment {
        kind,
        patch,
        citations,
        ..
    } = fragment;
    if state.kind != kind {
        return Err(ProxyError::protocol("Native response part type changed"));
    }
    state.apply(patch, budget)?;
    if let Some(citations) = citations {
        let invalid = || ProxyError::protocol("Invalid native URL citation sequence");
        let (earlier, appended) = match citations {
            Citations::Snapshot(all) => all
                .split_at_checked(state.citations.len())
                .ok_or_else(invalid)?,
            Citations::Added {
                index: annotation_index,
                value,
            } if annotation_index == state.citations.len() => {
                (&[][..], std::slice::from_ref(value))
            }
            Citations::Added { .. } => return Err(invalid()),
        };
        if state.citations.len() + appended.len() > MAX_CITATIONS_PER_PART {
            return Err(invalid());
        }
        for (value, previous) in earlier.iter().zip(&state.citations) {
            if parse_citation(value)? != *previous {
                return Err(ProxyError::protocol("Native URL citation changed"));
            }
        }
        budget.parts(appended.len())?;
        for value in appended {
            let citation = parse_citation(value)?;
            budget.bytes(citation.retained_bytes())?;
            state.citations.push(citation);
        }
    }
    // Native annotations can precede the text they reference. Validate the final span.
    if state.done
        && state
            .citations
            .iter()
            .any(|c| c.end_index > state.text.len())
    {
        return Err(ProxyError::protocol(
            "Native URL citation exceeds its text part",
        ));
    }
    Ok(())
}

fn parse_citation(value: &Value) -> Result<UrlCitation, ProxyError> {
    let invalid = || ProxyError::protocol("Invalid native URL citation");
    if !valid_citation(value) {
        return Err(invalid());
    }
    let offset = |field| {
        value[field]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(invalid)
    };
    let start_index = offset("start_index")?;
    let end_index = offset("end_index")?;
    if end_index > MAX_GENERATED_BYTES {
        return Err(invalid());
    }
    Ok(UrlCitation {
        url: string(value, "url")?.into(),
        title: string(value, "title")?.into(),
        start_index,
        end_index,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallKind {
    Tool(InputKind),
    Search,
}

#[derive(Default)]
struct CallIdentity {
    call: Option<CallKind>,
    result: Option<CallKind>,
}

pub(super) struct NativeRelay {
    client_model: String,
    model: String,
    account: String,
    generation: String,
    signer: ReasoningSigner,
    estimated_input: u64,
    include_encrypted: bool,
    allow_hosted_web_search: bool,
    id: Option<String>,
    public_id: Option<String>,
    created_at: Option<u64>,
    finished: bool,
    budget: Budget,
    items: BTreeMap<usize, Item>,
    ids: HashSet<String>,
    calls: HashMap<String, CallIdentity>,
}

impl NativeRelay {
    pub(super) fn new(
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
            allow_hosted_web_search: false,
            id: None,
            public_id: None,
            created_at: None,
            finished: false,
            budget: Budget::default(),
            items: BTreeMap::new(),
            ids: HashSet::new(),
            calls: HashMap::new(),
        }
    }

    pub(super) fn with_hosted_web_search(mut self, allowed: bool) -> Self {
        self.allow_hosted_web_search = allowed;
        self
    }

    pub(super) fn finished(&self) -> bool {
        self.finished
    }

    fn observe_id(&mut self, response: &Value) -> Result<(), ProxyError> {
        if let Some(id) = optional_id(response, "id")? {
            match &self.id {
                Some(current) if current != id => {
                    return Err(ProxyError::protocol("Native response ID changed"));
                }
                Some(_) => {}
                None => {
                    self.budget.bytes(id.len())?;
                    self.id = Some(id.into());
                }
            }
        }
        Ok(())
    }

    fn register(&mut self, id: Option<&str>, shape: Shape<'_>) -> Result<(), ProxyError> {
        if let Some(id) = id {
            if self.ids.contains(id) {
                return Err(ProxyError::protocol("Duplicate native response item ID"));
            }
            self.budget.bytes(id.len())?;
            self.ids.insert(id.into());
        }
        let (call_id, kind, is_call) = match shape {
            Shape::Call { call_id, kind, .. } => (call_id, CallKind::Tool(kind), true),
            Shape::Result { call_id, kind, .. } => (call_id, CallKind::Tool(kind), false),
            Shape::Search { call_id } => (call_id, CallKind::Search, true),
            _ => return Ok(()),
        };
        if !self.calls.contains_key(call_id) {
            self.budget.bytes(call_id.len())?;
        }
        let identity = self.calls.entry(call_id.into()).or_default();
        let (current, other) = if is_call {
            (&mut identity.call, identity.result)
        } else {
            (&mut identity.result, identity.call)
        };
        if current.is_some() || other.is_some_and(|other| other != kind) {
            return Err(ProxyError::protocol("Conflicting native tool call ID"));
        }
        *current = Some(kind);
        Ok(())
    }

    fn item(
        &mut self,
        index: usize,
        wire: &Value,
        source: Source,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        let id = optional_id(wire, "id")?;
        let shape = Shape::parse(wire, self.allow_hosted_web_search)?;
        let mut phase = source.phase(wire, shape)?;
        let mut item = if let Some(item) = self.items.remove(&index) {
            if source == Source::Added {
                return Err(ProxyError::protocol("Duplicate native response item start"));
            }
            item.check_identity(id, shape)?;
            item
        } else {
            self.register(id, shape)?;
            Item::new(id, shape, &mut self.budget)?
        };
        let old_phase = item.phase;
        match (source, old_phase, phase) {
            (Source::Added | Source::Done, Phase::Done | Phase::Incomplete, _)
            | (_, Phase::Incomplete, Phase::Done) => {
                return Err(ProxyError::protocol(
                    "Invalid native response item lifecycle",
                ));
            }
            (Source::IncompleteSnapshot, Phase::Done, Phase::Incomplete)
                if optional_string(wire, "status")?.is_none() =>
            {
                phase = Phase::Done
            }
            (_, Phase::Done, Phase::Incomplete) => {
                return Err(ProxyError::protocol(
                    "Completed native response item became incomplete",
                ));
            }
            _ => {}
        }
        item.observe_metadata(shape, &mut self.budget)?;
        self.apply_item(&mut item, wire, source, phase)?;
        item.phase = phase;
        if phase == Phase::Done
            && old_phase != Phase::Done
            && let Body::Reasoning {
                encrypted,
                signature,
                ..
            } = &mut item.body
            && let Some(cipher) = encrypted.take()
        {
            self.budget.bytes -= cipher.len();
            if let Some(id) = item.id.as_deref() {
                *signature =
                    self.signer
                        .sign(&self.account, &self.generation, &self.model, id, &cipher);
                self.budget
                    .bytes(signature.as_ref().map_or(0, String::len))?;
            }
        }
        // Codex CLI consumes calls from output_item.done, even for a provider
        // that only includes the final item in response.completed. Never repeat it.
        // Even a partial item commits the attempt, but never present a partial
        // tool call as executable via output_item.done.
        self.start(out);
        if source == Source::Added || (phase == Phase::Done && old_phase != Phase::Done) {
            let ty = if source == Source::Added {
                "response.output_item.added"
            } else {
                "response.output_item.done"
            };
            let mut payload = json!({"type":ty, "output_index":index});
            payload["item"] = item.public(phase == Phase::Open);
            out.push(frame(payload));
        }
        self.items.insert(index, item);
        Ok(())
    }

    fn apply_item(
        &mut self,
        item: &mut Item,
        wire: &Value,
        source: Source,
        phase: Phase,
    ) -> Result<(), ProxyError> {
        let budget = &mut self.budget;
        match &mut item.body {
            Body::Message { parts, .. } => apply_parts(
                parts,
                wire,
                PartSnapshot {
                    source,
                    old_phase: item.phase,
                    phase,
                    field: "content",
                    allow_citations: self.allow_hosted_web_search,
                },
                budget,
            )?,
            Body::Reasoning {
                summary,
                encrypted,
                signature,
            } => {
                apply_parts(
                    summary,
                    wire,
                    PartSnapshot {
                        source,
                        old_phase: item.phase,
                        phase,
                        field: "summary",
                        allow_citations: false,
                    },
                    budget,
                )?;
                if self.include_encrypted
                    && let Some(cipher) =
                        optional_string(wire, "encrypted_content")?.filter(|s| !s.is_empty())
                {
                    // Ciphertext is opaque, not an identity check. The first completion
                    // supersedes the added frame; a later snapshot cannot replace the
                    // envelope already sent to the client. Identity and summary checks
                    // above still apply to every snapshot.
                    if item.phase == Phase::Done {
                        if signature.is_none() && item.id.is_some() {
                            return Err(ProxyError::protocol(
                                "Native reasoning ciphertext arrived after completion",
                            ));
                        }
                    } else if encrypted.as_deref() != Some(cipher) {
                        if let Some(previous) = encrypted.take() {
                            budget.bytes -= previous.len();
                        }
                        budget.bytes(cipher.len())?;
                        *encrypted = Some(cipher.into());
                    }
                }
            }
            Body::Call { kind, input, .. } => {
                let full = if phase == Phase::Done {
                    Some(string(wire, kind.field())?)
                } else {
                    optional_string(wire, kind.field())?
                };
                if let Some(full) = full {
                    apply_fragment(
                        input,
                        Fragment {
                            part: 0,
                            kind: kind.delta(),
                            patch: Patch::snapshot(full, source, phase),
                            citations: None,
                        },
                        budget,
                    )?;
                }
                if *kind == InputKind::Function
                    && phase == Phase::Done
                    && item.phase != Phase::Done
                    && !serde_json::from_str::<Value>(&input.text)
                        .is_ok_and(|value| value.is_object())
                {
                    return Err(ProxyError::protocol(
                        "Native function arguments must be a JSON object",
                    ));
                }
            }
            Body::Result { output, .. } => {
                update_result(output, wire, item.phase, phase, budget)?;
            }
            Body::Search { arguments, .. } => {
                update_search(arguments, wire, item.phase, phase, budget)?;
            }
            Body::HostedSearch { action, .. } => {
                if let Some(next) = wire.get("action").filter(|value| !value.is_null())
                    && action.as_ref() != Some(next)
                {
                    if action.is_some() || item.phase == Phase::Done || !valid_action(next) {
                        return Err(ProxyError::protocol(
                            "Invalid or changed hosted web search action",
                        ));
                    }
                    budget.bytes(json_retained_bytes(next)?)?;
                    *action = Some(next.clone());
                }
            }
        }
        Ok(())
    }

    fn update(&mut self, event: &Value, fragment: Fragment<'_>) -> Result<(), ProxyError> {
        let index = event_index(event, "output_index")?;
        let item = self
            .items
            .get_mut(&index)
            .ok_or_else(|| ProxyError::protocol("Native delta preceded its item"))?;
        if item.phase != Phase::Open {
            return Err(ProxyError::protocol(
                "Native delta arrived after its item ended",
            ));
        }
        if optional_id(event, "item_id")?.is_some_and(|id| Some(id) != item.id.as_deref()) {
            return Err(ProxyError::protocol("Native delta item ID changed"));
        }
        if let Some(id) = optional_id(event, "call_id")?
            && !matches!(&item.body, Body::Call { call_id, .. } if call_id == id)
        {
            return Err(ProxyError::protocol("Native delta call ID changed"));
        }
        if let Some(name) = optional_string(event, "name")?
            && !matches!(&item.body, Body::Call { name: actual, .. } if actual == name)
        {
            return Err(ProxyError::protocol("Native delta call name changed"));
        }
        if let Some(namespace) = tool_identifier(event, "namespace", true)?
            && !matches!(&item.body, Body::Call { namespace: actual, .. } if actual.as_deref() == Some(namespace))
        {
            return Err(ProxyError::protocol("Native delta call namespace changed"));
        }
        item.part_update(fragment, &mut self.budget)
    }

    fn web_search_progress(
        &mut self,
        event: &Value,
        next: WebSearchProgress,
    ) -> Result<(), ProxyError> {
        let index = event_index(event, "output_index")?;
        let id = identifier(event, "item_id")?;
        let Some(Item {
            id: actual,
            phase: Phase::Open,
            body: Body::HostedSearch { progress, .. },
            ..
        }) = self.items.get_mut(&index)
        else {
            return Err(ProxyError::protocol(
                "Progress has no open hosted web search",
            ));
        };
        if actual.as_deref() != Some(id) || next < *progress {
            return Err(ProxyError::protocol("Invalid hosted web search progress"));
        }
        *progress = next;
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
        if let Some(output) = optional_array(response, "output")? {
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
            if self.items.values().any(|item| item.phase != Phase::Done) {
                return Err(ProxyError::protocol(
                    "Native response completed with an unfinished item",
                ));
            }
            if self.calls.values().any(|identity| identity.call.is_some()) {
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

    pub(super) fn accept_with_headers(
        &mut self,
        mut wire: Value,
        headers: &HeaderMap,
    ) -> Result<Vec<GenerationEvent>, ProxyError> {
        if self.finished {
            return Ok(Vec::new());
        }
        let event = &wire;
        let ty = string(event, "type")?;
        let reports_error = !event.get("error").is_none_or(Value::is_null)
            || !event.pointer("/response/error").is_none_or(Value::is_null);
        if let Some(error) = super::quota::classify(200, event, headers, crate::accounts::now())
            // The legacy classifier treats non-token incomplete terminals as generic failures.
            && !(ty == "response.incomplete" && error.kind == FailureKind::Upstream
                && error.upstream_status == Some(200) && !reports_error)
        {
            return Err(error);
        }
        let mut out = Vec::new();
        match ty {
            "codex.rate_limits" => {
                self.budget.bytes(json_retained_bytes(event)?)?;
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
            "response.web_search_call.in_progress"
            | "response.web_search_call.searching"
            | "response.web_search_call.completed" => {
                let progress = match ty {
                    "response.web_search_call.in_progress" => WebSearchProgress::InProgress,
                    "response.web_search_call.searching" => WebSearchProgress::Searching,
                    _ => WebSearchProgress::Completed,
                };
                self.web_search_progress(event, progress)?;
                out.push(frame(json!({"type":ty, "item_id":event["item_id"], "output_index":event["output_index"]})));
            }
            "response.output_item.added" | "response.output_item.done" => {
                let source = if ty == "response.output_item.added" {
                    Source::Added
                } else {
                    Source::Done
                };
                let wire = event
                    .get("item")
                    .ok_or_else(|| ProxyError::protocol("Native item event has no item"))?;
                self.item(event_index(event, "output_index")?, wire, source, &mut out)?;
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
            _ => {
                let fragment = event_fragment(ty, event, self.allow_hosted_web_search)?
                    .ok_or_else(|| ProxyError::protocol("Unsupported native response event"))?;
                self.update(event, fragment)?;
                public_fragment(&mut wire)?;
                out.push(frame(wire));
            }
        }
        Ok(out)
    }
}

fn append_metadata(
    current: &mut Option<String>,
    next: Option<&str>,
    open: bool,
    budget: &mut Budget,
) -> Result<(), ProxyError> {
    match (current.as_deref(), next) {
        (_, None) => Ok(()),
        (Some(current), Some(next)) if current == next => Ok(()),
        (None, Some(next)) if open => {
            budget.bytes(next.len())?;
            *current = Some(next.into());
            Ok(())
        }
        _ => Err(ProxyError::protocol(
            "Native response item metadata changed",
        )),
    }
}

fn update_result(
    current: &mut Option<Value>,
    wire: &Value,
    old_phase: Phase,
    phase: Phase,
    budget: &mut Budget,
) -> Result<(), ProxyError> {
    let Some(next) = wire.get("output").filter(|value| !value.is_null()) else {
        return if phase == Phase::Done {
            Err(ProxyError::protocol(
                "Completed native tool result has no output",
            ))
        } else {
            Ok(())
        };
    };
    if current.as_ref() == Some(next) {
        return Ok(());
    }
    let changed = || ProxyError::protocol("Native tool result changed");
    if old_phase == Phase::Done {
        return Err(changed());
    }
    match next {
        Value::String(next) => {
            let prefix = match current.as_ref() {
                None => "",
                Some(Value::String(prefix)) => prefix,
                _ => return Err(changed()),
            };
            let suffix = next.strip_prefix(prefix).ok_or_else(changed)?;
            budget.bytes(suffix.len())?;
        }
        Value::Array(parts) => {
            let prefix = match current.as_ref() {
                None => &[],
                Some(Value::Array(prefix)) => prefix.as_slice(),
                _ => return Err(changed()),
            };
            let suffix = parts.strip_prefix(prefix).ok_or_else(changed)?;
            budget.parts(suffix.len())?;
            for part in suffix {
                if !part.as_object().is_some_and(|object| object.len() == 2)
                    || string(part, "type")? != "input_text"
                    || part.get("text").and_then(Value::as_str).is_none()
                {
                    return Err(ProxyError::protocol("Unsupported native tool result part"));
                }
                budget.bytes(json_retained_bytes(part)?)?;
            }
        }
        _ => return Err(ProxyError::protocol("Invalid native tool result output")),
    }
    *current = Some(next.clone());
    Ok(())
}

fn update_search(
    current: &mut Option<Value>,
    wire: &Value,
    old_phase: Phase,
    phase: Phase,
    budget: &mut Budget,
) -> Result<(), ProxyError> {
    let arguments = wire.get("arguments").filter(|value| !value.is_null());
    if phase != Phase::Done
        && current.is_none()
        && arguments.is_none_or(|args| args.as_object().is_some_and(|object| object.is_empty()))
    {
        // Codex can announce the item with an empty argument stub.
        return Ok(());
    }
    let invalid = || ProxyError::protocol("Invalid client tool search arguments");
    let arguments = arguments.ok_or_else(invalid)?;
    let fields = arguments.as_object().ok_or_else(invalid)?;
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "query" | "limit"))
    {
        return Err(invalid());
    }
    let query = string(arguments, "query")?;
    if query.len() > MAX_TOOL_INPUT
        || query.trim().is_empty()
        || fields
            .get("limit")
            .is_some_and(|value| !value.is_null() && value.as_u64().is_none())
    {
        return Err(invalid());
    }
    if let Some(previous) = current {
        if previous == arguments {
            return Ok(());
        }
        return Err(ProxyError::protocol("Native tool search arguments changed"));
    }
    if old_phase == Phase::Done {
        return Err(ProxyError::protocol(
            "Native tool search arguments arrived after completion",
        ));
    }
    budget.bytes(json_retained_bytes(arguments)?)?;
    *current = Some(arguments.clone());
    Ok(())
}

struct PartSnapshot {
    source: Source,
    old_phase: Phase,
    phase: Phase,
    field: &'static str,
    allow_citations: bool,
}

fn apply_parts(
    parts: &mut Vec<Part>,
    wire: &Value,
    snapshot: PartSnapshot,
    budget: &mut Budget,
) -> Result<(), ProxyError> {
    let PartSnapshot {
        source,
        old_phase,
        phase,
        field,
        allow_citations,
    } = snapshot;
    let full = optional_array(wire, field)?;
    if phase == Phase::Done && full.is_none() {
        return Err(ProxyError::protocol(
            "Completed native item omitted its content",
        ));
    }
    let Some(full) = full else {
        return Ok(());
    };
    if full.len() > MAX_INDEX
        || (source != Source::Added && full.len() < parts.len())
        || (old_phase == Phase::Done && full.len() != parts.len())
    {
        return Err(ProxyError::protocol("Invalid native response part count"));
    }
    for (part_index, wire) in full.iter().enumerate() {
        let (kind, text) = parse_part(field == "summary", wire)?;
        let part = part_state(parts, part_index, kind, budget)?;
        let citations = if kind == ItemDeltaKind::Text {
            text_citations(wire, allow_citations)?
        } else {
            None
        };
        if old_phase == Phase::Done
            && matches!(&citations, Some(Citations::Snapshot(values)) if values.len() != part.citations.len())
        {
            return Err(ProxyError::protocol(
                "Native citations changed after item completion",
            ));
        }
        apply_fragment(
            part,
            Fragment {
                part: part_index,
                kind,
                patch: Patch::snapshot(text, source, phase),
                citations,
            },
            budget,
        )?;
    }
    Ok(())
}

fn text_citations(
    value: &Value,
    allow_citations: bool,
) -> Result<Option<Citations<'_>>, ProxyError> {
    let annotations = optional_array(value, "annotations")?;
    if optional_array(value, "logprobs")?.is_some_and(|values| !values.is_empty())
        || (!allow_citations && annotations.is_some_and(|values| !values.is_empty()))
    {
        return Err(ProxyError::protocol(
            "Unsupported native output text metadata",
        ));
    }
    Ok(annotations.map(Citations::Snapshot))
}

fn parse_part(summary: bool, part: &Value) -> Result<(ItemDeltaKind, &str), ProxyError> {
    match (summary, string(part, "type")?) {
        (false, "output_text") => Ok((ItemDeltaKind::Text, string(part, "text")?)),
        (false, "refusal") => Ok((ItemDeltaKind::Refusal, string(part, "refusal")?)),
        (true, "summary_text") => Ok((ItemDeltaKind::Summary, string(part, "text")?)),
        _ => Err(ProxyError::protocol(
            "Unsupported native response part type",
        )),
    }
}

fn event_fragment<'a>(
    ty: &str,
    event: &'a Value,
    allow_citations: bool,
) -> Result<Option<Fragment<'a>>, ProxyError> {
    if allow_citations && ty == "response.output_text.annotation.added" {
        return Ok(Some(Fragment {
            kind: ItemDeltaKind::Text,
            part: event_index(event, "content_index")?,
            patch: Patch::Metadata,
            citations: Some(Citations::Added {
                index: event_index(event, "annotation_index")?,
                value: event.get("annotation").unwrap_or(&Value::Null),
            }),
        }));
    }
    let (kind, part, patch, metadata) = match ty {
        "response.content_part.added"
        | "response.content_part.done"
        | "response.reasoning_summary_part.added"
        | "response.reasoning_summary_part.done" => {
            let summary = ty.starts_with("response.reasoning_");
            let index = if summary {
                "summary_index"
            } else {
                "content_index"
            };
            let wire = event.get("part").unwrap_or(&Value::Null);
            let (kind, text) = parse_part(summary, wire)?;
            let patch = if ty.ends_with(".added") {
                Patch::Added(text)
            } else {
                Patch::Done(text)
            };
            (kind, event_index(event, index)?, patch, wire)
        }
        _ => {
            let Some((base, ending)) = ty.rsplit_once('.') else {
                return Ok(None);
            };
            let (kind, index, field) = match base {
                "response.output_text" => (ItemDeltaKind::Text, Some("content_index"), "text"),
                "response.refusal" => (ItemDeltaKind::Refusal, Some("content_index"), "refusal"),
                "response.reasoning_summary_text" => {
                    (ItemDeltaKind::Summary, Some("summary_index"), "text")
                }
                "response.function_call_arguments" => (ItemDeltaKind::Function, None, "arguments"),
                "response.custom_tool_call_input" => (ItemDeltaKind::Custom, None, "input"),
                _ => return Ok(None),
            };
            let patch = match ending {
                "delta" => Patch::Delta(string(event, "delta")?),
                "done" => Patch::Done(string(event, field)?),
                _ => return Ok(None),
            };
            (
                kind,
                index.map_or(Ok(0), |index| event_index(event, index))?,
                patch,
                event,
            )
        }
    };
    let citations = if kind == ItemDeltaKind::Text {
        text_citations(metadata, allow_citations)?
    } else {
        None
    };
    Ok(Some(Fragment {
        part,
        kind,
        patch,
        citations,
    }))
}

fn event_index(event: &Value, field: &str) -> Result<usize, ProxyError> {
    event
        .get(field)
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .filter(|&index| index < MAX_INDEX)
        .ok_or_else(|| ProxyError::protocol("Missing or out-of-bounds native response index"))
}

fn optional_string<'a>(value: &'a Value, field: &str) -> Result<Option<&'a str>, ProxyError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(ProxyError::protocol("Invalid native response string field")),
    }
}

fn string<'a>(value: &'a Value, field: &str) -> Result<&'a str, ProxyError> {
    optional_string(value, field)?
        .ok_or_else(|| ProxyError::protocol("Missing native response string field"))
}

fn optional_id<'a>(value: &'a Value, field: &str) -> Result<Option<&'a str>, ProxyError> {
    let id = optional_string(value, field)?;
    if id.is_some_and(|id| {
        id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    }) {
        return Err(ProxyError::protocol("Invalid native response identifier"));
    }
    Ok(id)
}

fn identifier<'a>(value: &'a Value, field: &str) -> Result<&'a str, ProxyError> {
    optional_id(value, field)?
        .ok_or_else(|| ProxyError::protocol("Missing native response identifier"))
}

fn tool_identifier<'a>(
    value: &'a Value,
    field: &str,
    allow_empty: bool,
) -> Result<Option<&'a str>, ProxyError> {
    let id = optional_string(value, field)?;
    if id.is_some_and(|id| {
        (!allow_empty && id.is_empty())
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }) {
        return Err(ProxyError::protocol(
            "Invalid native tool name or namespace",
        ));
    }
    Ok(id)
}

fn present(value: &Value, field: &str) -> bool {
    value.get(field).is_some_and(|value| !value.is_null())
}

fn optional_array<'a>(value: &'a Value, field: &str) -> Result<Option<&'a [Value]>, ProxyError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(values)) => Ok(Some(values)),
        _ => Err(ProxyError::protocol("Invalid native response array field")),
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
    fn delta_identity_and_done_prefix_must_match_streamed_call() {
        for invalid in [
            json!({ "type": "response.function_call_arguments.delta", "item_id": "other", "output_index": 0, "delta": "x" }),
            json!({ "type": "response.function_call_arguments.done", "item_id": "f", "call_id": "other", "output_index": 0, "arguments": "ab" }),
            json!({ "type": "response.function_call_arguments.done", "item_id": "f", "output_index": 0, "arguments": "overwrite" }),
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
    fn completed_function_arguments_must_be_a_json_object() {
        let mut t = translator(false);
        let result = t.accept(&json!({
            "type": "response.output_item.done", "output_index": 0,
            "item": { "type": "function_call", "id": "f", "call_id": "c",
                "name": "read", "arguments": "[1]" }
        }));
        assert!(result.is_err());
    }

    #[test]
    fn streamed_tool_input_obeys_the_continuation_limit() {
        let chunk = "x".repeat(MAX_TOOL_INPUT);
        for kind in [ItemDeltaKind::Function, ItemDeltaKind::Custom] {
            let mut part = Part::new(kind);
            let mut budget = Budget::default();
            part.apply(Patch::Delta(&chunk), &mut budget).unwrap();
            assert!(part.apply(Patch::Delta("x"), &mut budget).is_err());
        }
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
    fn rejects_opaque_items_and_unknown_semantic_events_before_output() {
        let mut t = translator(false);
        assert!(
            t.accept(&json!({"type":"codex.response.metadata"}))
                .unwrap()
                .iter()
                .all(|event| !event.commits_generation())
        );
        assert!(
            t.accept(&json!({"type":"response.unverified_tool.delta"}))
                .is_err()
        );
        let mut t = translator(false);
        assert!(
            t.accept(&json!({
                "type":"response.output_item.done","output_index":0,
                "item":{"type":"function_call","name":"lookup","call_id":"call_0",
                    "arguments":"{}","encrypted_function_args":["opaque"]}
            }))
            .is_err()
        );
    }

    #[test]
    fn hosted_web_search_commits_on_start_and_ends_without_a_client_tool_turn() {
        for action in [
            json!({"type":"search", "query":"example", "queries":["sample"]}),
            json!({"type":"open_page", "url":"https://example.invalid"}),
            json!({"type":"find_in_page", "url":"https://example.invalid", "pattern":"sample"}),
        ] {
            let mut t = translator(false).with_hosted_web_search(true);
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
    fn hosted_web_search_rejects_unconsented_or_opaque_output_before_start() {
        let item = json!({"type":"web_search_call", "id":"ws_fixture", "status":"completed"});
        let event =
            |item| json!({"type":"response.output_item.done", "output_index":0, "item":item});
        assert!(translator(false).accept(&event(item.clone())).is_err());
        for (field, value) in [
            ("encrypted_content", json!("opaque")),
            ("action", json!({"type":"other"})),
            (
                "action",
                json!({"type":"search", "authorization":"private"}),
            ),
            (
                "action",
                json!({"type":"open_page", "url":"https://user:pass@example.invalid"}),
            ),
        ] {
            let mut invalid = item.clone();
            invalid[field] = value;
            let mut t = translator(false).with_hosted_web_search(true);
            assert!(t.accept(&event(invalid)).is_err());
            assert!(t.public_id.is_none());
        }
    }

    #[test]
    fn url_citation_keeps_native_order_and_cannot_change_at_item_completion() {
        let mut t = translator(false).with_hosted_web_search(true);
        t.accept(&json!({
            "type":"response.output_item.added", "output_index":0,
            "item":{"type":"message", "id":"msg", "content":[]},
        }))
        .unwrap();
        let citation = json!({
            "type":"url_citation", "url":"https://example.invalid", "title":"Source",
            "start_index":0, "end_index":6,
        });
        let added = t
            .accept(&json!({
                "type":"response.output_text.annotation.added", "output_index":0,
                "item_id":"msg", "content_index":0, "annotation_index":0, "annotation":citation,
            }))
            .unwrap();
        assert_eq!(payload(&added[0])["annotation"], citation);
        let delta = t
            .accept(&json!({
                "type":"response.output_text.delta", "output_index":0,
                "item_id":"msg", "content_index":0, "delta":"Source",
            }))
            .unwrap();
        assert_eq!(delta.len(), 1);
        assert_eq!(payload(&delta[0])["delta"], "Source");
        let mut changed = citation;
        changed["title"] = json!("Changed");
        assert!(
            t.accept(&json!({
                "type":"response.output_item.done", "output_index":0,
                "item":{"type":"message", "id":"msg", "content":[
                    {"type":"output_text", "text":"Source", "annotations":[changed]},
                ]},
            }))
            .is_err()
        );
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
        t.budget.bytes = MAX_GENERATED_BYTES;
        assert!(
            t.accept(&json!({
                "type": "response.output_text.delta", "output_index": 0, "content_index": 0,
                "item_id": "m", "delta": "x"
            }))
            .is_err()
        );
    }
}
