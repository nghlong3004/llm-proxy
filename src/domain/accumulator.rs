//! Buffer the same normalized events used for SSE; there is no second generation path.
use crate::{domain::error::ProxyError, domain::*};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default)]
pub struct Accumulator {
    id: Option<String>,
    model: String,
    content: BTreeMap<usize, Content>,
    open: BTreeSet<usize>,
    arguments: HashMap<usize, String>,
    terminal: Option<(Usage, StopReason)>,
    native_end_turn: Option<bool>,
    bytes: usize,
}

impl Accumulator {
    fn reserve(&mut self, bytes: usize) -> Result<(), ProxyError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_GENERATED_BYTES {
            Err(ProxyError::protocol("Buffered response exceeds 16 MiB"))
        } else {
            Ok(())
        }
    }

    pub fn block(&self, index: usize) -> Option<&Content> {
        self.content.get(&index)
    }

    pub fn blocks(&self) -> impl Iterator<Item = (usize, &Content, bool)> {
        self.content
            .iter()
            .map(|(&index, content)| (index, content, !self.open.contains(&index)))
    }

    fn open_item(&mut self, index: usize) -> Option<&mut TranscriptItem> {
        match self.content.get_mut(&index) {
            Some(Content::Item(item)) if self.open.contains(&index) => Some(item.as_mut()),
            _ => None,
        }
    }

    pub fn accept(&mut self, event: GenerationEvent) -> Result<(), ProxyError> {
        if self.terminal.is_some() && event.commits_generation() {
            return Err(ProxyError::protocol("Generation event after completion"));
        }
        match event {
            GenerationEvent::Start { id, model, .. } => {
                if self.id.is_some() {
                    return Err(ProxyError::protocol("Duplicate message start"));
                }
                self.reserve(id.capacity().saturating_add(model.capacity()))?;
                self.id = Some(id);
                self.model = model;
            }
            GenerationEvent::BlockStart { index, block } => {
                if index >= 4096 {
                    return Err(ProxyError::protocol("Too many response content blocks"));
                }
                if self.content.contains_key(&index)
                    || (!matches!(block, Content::Item(_)) && index != self.content.len())
                {
                    return Err(ProxyError::protocol("Conflicting content block index"));
                }
                self.reserve(block.retained_bytes()?)?;
                self.open.insert(index);
                self.content.insert(index, block);
            }
            GenerationEvent::TextDelta { index, text } => {
                self.reserve(text.len())?;
                if let Some(Content::Text(value)) = self.content.get_mut(&index) {
                    value.push_str(&text);
                } else {
                    return Err(ProxyError::protocol("Text delta has no text block"));
                }
            }
            GenerationEvent::ThinkingDelta { index, text } => {
                self.reserve(text.len())?;
                if let Some(Content::Thinking { summary, .. }) = self.content.get_mut(&index) {
                    summary.push_str(&text);
                } else {
                    return Err(ProxyError::protocol("Thinking delta has no thinking block"));
                }
            }
            GenerationEvent::Signature { index, signature } => {
                self.reserve(signature.capacity())?;
                let value = match self.content.get_mut(&index) {
                    Some(Content::Thinking { signature, .. }) => signature,
                    Some(Content::Item(item)) if self.open.contains(&index) => {
                        let TranscriptItem::Reasoning { signature, .. } = item.as_mut() else {
                            return Err(ProxyError::protocol("Signature has no reasoning item"));
                        };
                        signature
                    }
                    _ => return Err(ProxyError::protocol("Signature has no thinking block")),
                };
                *value = Some(signature);
            }
            GenerationEvent::ToolArgumentsDelta { index, json } => {
                if !matches!(self.content.get(&index), Some(Content::ToolCall { .. })) {
                    return Err(ProxyError::protocol("Tool delta has no tool block"));
                }
                self.reserve(json.len())?;
                self.arguments.entry(index).or_default().push_str(&json);
            }
            GenerationEvent::ItemDelta {
                index,
                part,
                kind,
                text,
            } => {
                self.reserve(
                    text.len()
                        .saturating_add(std::mem::size_of::<MessagePart>()),
                )?;
                match self.content.get_mut(&index) {
                    Some(Content::Item(item)) if self.open.contains(&index) => {
                        item.append_delta(part, kind, &text)?;
                    }
                    _ => return Err(ProxyError::protocol("Delta has no open item")),
                }
            }
            GenerationEvent::ItemCitation {
                index,
                part,
                citation,
            } => {
                self.reserve(citation.retained_bytes())?;
                let Some(TranscriptItem::Message { parts, .. }) = self.open_item(index) else {
                    return Err(ProxyError::protocol("Citation has no open message item"));
                };
                let Some(MessagePart::Text { citations, .. }) = parts.get_mut(part) else {
                    return Err(ProxyError::protocol("Citation has no output text part"));
                };
                citations.push(citation);
            }
            GenerationEvent::HostedWebSearchAction { index, action } => {
                self.reserve(json_retained_bytes(&action)?)?;
                let Some(TranscriptItem::HostedWebSearch {
                    action: current, ..
                }) = self.open_item(index)
                else {
                    return Err(ProxyError::protocol("Action has no open hosted web search"));
                };
                if current.replace(action).is_some() {
                    return Err(ProxyError::protocol("Hosted web search action changed"));
                }
            }
            GenerationEvent::ItemPhase { index, phase } => {
                self.reserve(phase.capacity())?;
                let Some(Content::Item(item)) = self
                    .content
                    .get_mut(&index)
                    .filter(|_| self.open.contains(&index))
                else {
                    return Err(ProxyError::protocol("Phase has no open message item"));
                };
                let TranscriptItem::Message { phase: current, .. } = item.as_mut() else {
                    return Err(ProxyError::protocol("Phase has no message item"));
                };
                if current.as_ref().is_some_and(|value| value != &phase) {
                    return Err(ProxyError::protocol("Message phase changed"));
                }
                *current = Some(phase);
            }
            GenerationEvent::NativeMetadata { end_turn } => {
                if self.native_end_turn.replace(end_turn).is_some() {
                    return Err(ProxyError::protocol("Duplicate native terminal metadata"));
                }
            }
            GenerationEvent::BlockEnd { index } => {
                if !self.open.remove(&index) {
                    return Err(ProxyError::protocol("Block end has no open content block"));
                }
                if let Some(args) = self.arguments.remove(&index) {
                    self.reserve(json_argument_bytes(&args)?.saturating_sub(args.len()))?;
                    let parsed = serde_json::from_str(&args)
                        .map_err(|_| ProxyError::protocol("Invalid JSON tool arguments"))?;
                    if let Some(Content::ToolCall { arguments, .. }) = self.content.get_mut(&index)
                    {
                        *arguments = parsed;
                    }
                }
                if let Some(Content::Item(item)) = self.content.get(&index) {
                    item.validate_output()?;
                }
            }
            GenerationEvent::Finish { usage, reason } => {
                if self.id.is_none()
                    || (!reason.incomplete()
                        && self.open.iter().any(|index| {
                            self.arguments.contains_key(index)
                                || matches!(self.content.get(index), Some(Content::Item(_)))
                        }))
                {
                    return Err(ProxyError::protocol(
                        "Generation ended with unfinished content",
                    ));
                }
                self.terminal = Some((usage, reason));
            }
            GenerationEvent::NativeFrame(_) => {
                return Err(ProxyError::protocol("Native frame in normalized output"));
            }
            GenerationEvent::Ping | GenerationEvent::QuotaSnapshot(_) => {}
        }
        Ok(())
    }

    pub fn finish(self) -> Result<GenerationOutput, ProxyError> {
        let (usage, reason) = self
            .terminal
            .ok_or_else(|| ProxyError::protocol("Upstream stream ended before completion"))?;
        let unfinished = self
            .content
            .keys()
            .enumerate()
            .filter_map(|(position, index)| self.open.contains(index).then_some(position))
            .collect();
        Ok(GenerationOutput {
            id: self
                .id
                .ok_or_else(|| ProxyError::protocol("Response has no message start"))?,
            model: self.model,
            content: self.content.into_values().collect(),
            unfinished,
            native_end_turn: self.native_end_turn,
            usage,
            reason,
        })
    }
}
