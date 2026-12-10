//! Translate Codex Responses events without flattening native output items.
use super::reasoning::ReasoningSigner;
use crate::domain::{
    error::{FailureKind, ProxyError},
    *,
};
use axum::http::HeaderMap;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_INDEX: usize = 4096;
const MAX_TOOL_INPUT: usize = 1024 * 1024;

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
    fn phase(self, item: &Value) -> Result<Phase, ProxyError> {
        let status = optional_string(item, "status")?;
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
    announced: bool,
    done: bool,
}

impl Part {
    fn new(kind: ItemDeltaKind) -> Self {
        Self {
            kind,
            text: String::new(),
            announced: false,
            done: false,
        }
    }

    fn apply<'a>(&mut self, patch: Patch<'a>, budget: &mut Budget) -> Result<&'a str, ProxyError> {
        let suffix = match patch {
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
        Ok(suffix)
    }
}

struct Fragment<'a> {
    part: usize,
    kind: ItemDeltaKind,
    patch: Patch<'a>,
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
}

struct Item {
    id: Option<String>,
    body: Body,
    phase: Phase,
    started: bool,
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
}

impl<'a> Shape<'a> {
    fn parse(item: &'a Value) -> Result<Self, ProxyError> {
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
            started: false,
        })
    }

    fn check_identity(&self, id: Option<&str>, shape: Shape<'_>) -> Result<(), ProxyError> {
        let same = match (&self.body, shape) {
            (Body::Message { .. }, Shape::Message { .. })
            | (Body::Reasoning { .. }, Shape::Reasoning) => true,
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
        index: usize,
        shape: Shape<'_>,
        budget: &mut Budget,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        let mutable = self.phase != Phase::Done;
        match (&mut self.body, shape) {
            (Body::Message { phase, .. }, Shape::Message { phase: next }) => {
                if append_metadata(phase, next, mutable, budget)?
                    && self.started
                    && let Some(phase) = phase
                {
                    out.push(GenerationEvent::ItemPhase {
                        index,
                        phase: phase.clone(),
                    });
                }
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

    fn block(&self) -> Option<TranscriptItem> {
        let id = self.id.clone();
        Some(match &self.body {
            Body::Message { phase, .. } => TranscriptItem::Message {
                id,
                phase: phase.clone(),
                parts: Vec::new(),
            },
            Body::Reasoning { .. } => TranscriptItem::Reasoning {
                id,
                summary: Vec::new(),
                signature: None,
            },
            Body::Call {
                kind,
                call_id,
                name,
                namespace,
                ..
            } => TranscriptItem::Call {
                item_id: id,
                call_id: call_id.clone(),
                name: name.clone(),
                namespace: namespace.clone(),
                input: match kind {
                    InputKind::Function => ToolInput::Function(String::new()),
                    InputKind::Custom => ToolInput::Custom(String::new()),
                },
            },
            // Results and search calls are snapshots, not delta streams.
            Body::Result {
                kind,
                call_id,
                name,
                namespace,
                output,
            } => TranscriptItem::Result {
                item_id: id,
                call_id: call_id.clone(),
                custom: *kind == InputKind::Custom,
                name: name.clone(),
                namespace: namespace.clone(),
                output: output.clone()?,
            },
            Body::Search { call_id, arguments } => TranscriptItem::Extension {
                id,
                payload: json!({
                    "type": "tool_search_call", "call_id": call_id,
                    "execution": "client", "arguments": arguments.as_ref()?,
                }),
            },
        })
    }

    fn deferred(&self) -> bool {
        matches!(self.body, Body::Result { .. } | Body::Search { .. })
    }

    fn take_start(&mut self, index: usize) -> Option<GenerationEvent> {
        if self.started {
            return None;
        }
        let block = self.block()?;
        self.started = true;
        Some(GenerationEvent::BlockStart {
            index,
            block: Content::Item(Box::new(block)),
        })
    }

    fn part_update(
        &mut self,
        index: usize,
        fragment: Fragment<'_>,
        budget: &mut Budget,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        let Fragment { part, kind, patch } = fragment;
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
        emit_part(index, part, kind, state, patch, budget, out)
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

fn emit_part(
    index: usize,
    part: usize,
    kind: ItemDeltaKind,
    state: &mut Part,
    patch: Patch<'_>,
    budget: &mut Budget,
    out: &mut Vec<GenerationEvent>,
) -> Result<(), ProxyError> {
    if state.kind != kind {
        return Err(ProxyError::protocol("Native response part type changed"));
    }
    let suffix = state.apply(patch, budget)?;
    // Even an empty first event creates a typed part for the buffered and streaming lanes.
    if !suffix.is_empty() || !state.announced {
        state.announced = true;
        out.push(GenerationEvent::ItemDelta {
            index,
            part,
            kind,
            text: suffix.into(),
        });
    }
    Ok(())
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

pub(super) struct NativeTranslator {
    client_model: String,
    model: String,
    account: String,
    generation: String,
    signer: ReasoningSigner,
    estimated_input: u64,
    include_encrypted: bool,
    id: Option<String>,
    started: bool,
    finished: bool,
    budget: Budget,
    items: BTreeMap<usize, Item>,
    ids: HashSet<String>,
    calls: HashMap<String, CallIdentity>,
}

impl NativeTranslator {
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
            id: None,
            started: false,
            finished: false,
            budget: Budget::default(),
            items: BTreeMap::new(),
            ids: HashSet::new(),
            calls: HashMap::new(),
        }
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

    fn start(&mut self, out: &mut Vec<GenerationEvent>) {
        if !self.started {
            self.started = true;
            out.push(GenerationEvent::Start {
                id: self
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("resp_{}", uuid::Uuid::new_v4().simple())),
                model: self.client_model.clone(),
                input_tokens: self.estimated_input,
            });
        }
    }

    fn begin_item(&mut self, index: usize, item: &mut Item, out: &mut Vec<GenerationEvent>) {
        if let Some(start) = item.take_start(index) {
            self.start(out);
            out.push(start);
        }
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
        let shape = Shape::parse(wire)?;
        let mut phase = source.phase(wire)?;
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
        item.observe_metadata(index, shape, &mut self.budget, out)?;
        if !item.deferred() {
            self.begin_item(index, &mut item, out);
        }
        self.apply_item(index, &mut item, wire, source, phase, out)?;
        item.phase = phase;
        if phase == Phase::Done && old_phase != Phase::Done {
            self.begin_item(index, &mut item, out);
            if let Body::Reasoning {
                encrypted: Some(encrypted),
                ..
            } = &item.body
                && let Some(id) = item.id.as_deref()
                && let Some(signature) =
                    self.signer
                        .sign(&self.account, &self.generation, &self.model, id, encrypted)
            {
                self.budget.bytes(signature.len())?;
                out.push(GenerationEvent::Signature { index, signature });
            }
            out.push(GenerationEvent::BlockEnd { index });
        }
        self.items.insert(index, item);
        Ok(())
    }

    fn apply_item(
        &mut self,
        index: usize,
        item: &mut Item,
        wire: &Value,
        source: Source,
        phase: Phase,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        let budget = &mut self.budget;
        match &mut item.body {
            Body::Message { parts, .. } => apply_parts(
                index,
                parts,
                wire,
                (source, item.phase, phase),
                "content",
                budget,
                out,
            )?,
            Body::Reasoning { summary, encrypted } => {
                apply_parts(
                    index,
                    summary,
                    wire,
                    (source, item.phase, phase),
                    "summary",
                    budget,
                    out,
                )?;
                if self.include_encrypted
                    && let Some(cipher) =
                        optional_string(wire, "encrypted_content")?.filter(|s| !s.is_empty())
                {
                    match encrypted {
                        Some(current) if current != cipher => {
                            return Err(ProxyError::protocol(
                                "Native reasoning ciphertext changed",
                            ));
                        }
                        Some(_) => {}
                        None if item.phase == Phase::Done => {
                            return Err(ProxyError::protocol(
                                "Native reasoning ciphertext arrived after completion",
                            ));
                        }
                        None => {
                            budget.bytes(cipher.len())?;
                            *encrypted = Some(cipher.into());
                        }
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
                    emit_part(
                        index,
                        0,
                        kind.delta(),
                        input,
                        Patch::snapshot(full, source, phase),
                        budget,
                        out,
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
        }
        Ok(())
    }

    fn update(
        &mut self,
        event: &Value,
        fragment: Fragment<'_>,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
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
        item.part_update(index, fragment, &mut self.budget, out)
    }

    fn terminal(
        &mut self,
        response: &Value,
        incomplete: bool,
        out: &mut Vec<GenerationEvent>,
    ) -> Result<(), ProxyError> {
        self.observe_id(response)?;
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
        self.start(out);
        self.finished = true;
        if let Some(end_turn) = response.get("end_turn").and_then(Value::as_bool) {
            out.push(GenerationEvent::NativeMetadata { end_turn });
        }
        out.push(GenerationEvent::Finish { usage, reason });
        Ok(())
    }

    #[cfg(test)]
    fn accept(&mut self, event: &Value) -> Result<Vec<GenerationEvent>, ProxyError> {
        self.accept_with_headers(event, &HeaderMap::new())
    }

    pub(super) fn accept_with_headers(
        &mut self,
        event: &Value,
        headers: &HeaderMap,
    ) -> Result<Vec<GenerationEvent>, ProxyError> {
        if self.finished {
            return Ok(Vec::new());
        }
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
                self.observe_id(event.get("response").unwrap_or(&Value::Null))?;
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
                let fragment = event_fragment(ty, event)?
                    .ok_or_else(|| ProxyError::protocol("Unsupported native response event"))?;
                self.update(event, fragment, &mut out)?;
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
) -> Result<bool, ProxyError> {
    match (current.as_deref(), next) {
        (_, None) => Ok(false),
        (Some(current), Some(next)) if current == next => Ok(false),
        (None, Some(next)) if open => {
            budget.bytes(next.len())?;
            *current = Some(next.into());
            Ok(true)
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

fn apply_parts(
    index: usize,
    parts: &mut Vec<Part>,
    wire: &Value,
    (source, old_phase, phase): (Source, Phase, Phase),
    field: &str,
    budget: &mut Budget,
    out: &mut Vec<GenerationEvent>,
) -> Result<(), ProxyError> {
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
    for (part_index, part) in full.iter().enumerate() {
        let (kind, text) = parse_part(field == "summary", part)?;
        let part = part_state(parts, part_index, kind, budget)?;
        emit_part(
            index,
            part_index,
            kind,
            part,
            Patch::snapshot(text, source, phase),
            budget,
            out,
        )?;
    }
    Ok(())
}

fn reject_text_metadata(value: &Value) -> Result<(), ProxyError> {
    for field in ["annotations", "logprobs"] {
        if optional_array(value, field)?.is_some_and(|values| !values.is_empty()) {
            return Err(ProxyError::protocol(
                "Unsupported native output text metadata",
            ));
        }
    }
    Ok(())
}

fn parse_part(summary: bool, part: &Value) -> Result<(ItemDeltaKind, &str), ProxyError> {
    match (summary, string(part, "type")?) {
        (false, "output_text") => {
            reject_text_metadata(part)?;
            Ok((ItemDeltaKind::Text, string(part, "text")?))
        }
        (false, "refusal") => Ok((ItemDeltaKind::Refusal, string(part, "refusal")?)),
        (true, "summary_text") => Ok((ItemDeltaKind::Summary, string(part, "text")?)),
        _ => Err(ProxyError::protocol(
            "Unsupported native response part type",
        )),
    }
}

fn event_fragment<'a>(ty: &str, event: &'a Value) -> Result<Option<Fragment<'a>>, ProxyError> {
    let (kind, part, patch) = match ty {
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
            let (kind, text) = parse_part(summary, event.get("part").unwrap_or(&Value::Null))?;
            let patch = if ty.ends_with(".added") {
                Patch::Added(text)
            } else {
                Patch::Done(text)
            };
            (kind, event_index(event, index)?, patch)
        }
        _ => {
            let Some((base, ending)) = ty.rsplit_once('.') else {
                return Ok(None);
            };
            let (kind, index, field) = match base {
                "response.output_text" => {
                    reject_text_metadata(event)?;
                    (ItemDeltaKind::Text, Some("content_index"), "text")
                }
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
            )
        }
    };
    Ok(Some(Fragment { part, kind, patch }))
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

    fn translator(include_encrypted: bool) -> NativeTranslator {
        NativeTranslator::new(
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
        let [
            GenerationEvent::Start { id, model, .. },
            GenerationEvent::BlockStart { index: 2, block },
        ] = events.as_slice()
        else {
            panic!("Unexpected start sequence: {events:?}");
        };
        assert_eq!(id, "resp_real");
        assert_eq!(model, "client-model");
        assert!(
            matches!(block, Content::Item(item) if matches!(&**item, TranscriptItem::Message { id: Some(id), .. } if id == "msg_real"))
        );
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
        assert!(matches!(events.as_slice(), [
            GenerationEvent::BlockStart { index: 0, .. },
            GenerationEvent::ItemDelta { index: 0, kind: ItemDeltaKind::Custom, text: input, .. },
            GenerationEvent::BlockEnd { index: 0 },
            GenerationEvent::ItemDelta { index: 1, part: 0, kind: ItemDeltaKind::Text, text: suffix },
            GenerationEvent::ItemDelta { index: 1, part: 1, kind: ItemDeltaKind::Refusal, text: refusal },
            GenerationEvent::BlockEnd { index: 1 },
            GenerationEvent::Finish { usage: Usage { input: 12, output: 6, .. }, reason: StopReason::ToolUse },
        ] if input == "literal input" && suffix == "lo" && refusal == "no"));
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
            assert!(
                matches!(events.as_slice(), [GenerationEvent::Finish { reason, .. }] if *reason == expected)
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

    #[test]
    fn replay_signature_is_opt_in_and_scoped_to_upstream_identity() {
        let frame = json!({
            "type": "response.output_item.done", "output_index": 0,
            "item": { "type": "reasoning", "id": "r0", "encrypted_content": "ciphertext",
                "summary": [{ "type": "summary_text", "text": "summary" }] }
        });
        let events = translator(true).accept(&frame).unwrap();
        let signer = ReasoningSigner::new([1; 32]);
        let [
            ..,
            GenerationEvent::Signature {
                index: 0,
                signature,
            },
            GenerationEvent::BlockEnd { index: 0 },
        ] = events.as_slice()
        else {
            panic!("Reasoning item is missing its signature");
        };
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
            !events
                .iter()
                .any(|event| matches!(event, GenerationEvent::Signature { .. }))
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
            assert!(t.accept(&call(index, expected)).unwrap().iter().any(|event| matches!(event,
                GenerationEvent::BlockStart { block: Content::Item(item), .. }
                    if matches!(item.as_ref(), TranscriptItem::Call { namespace: Some(ns), name, .. }
                        if ns == expected && name == "lookup"))));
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
