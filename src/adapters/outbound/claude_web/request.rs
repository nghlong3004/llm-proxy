use crate::{
    adapters::outbound::http::encode_bounded,
    config::CLAUDE_WEB_PROVIDER,
    domain::error::ProxyError,
    domain::{Content, GenerationRequest, ReasoningEffort, RequestPurpose, Role, ToolChoice},
    ports::request_routing::{RequestRoute, RouteOptions},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use uuid::Uuid;

const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_IMAGES: usize = 16;
const DEFAULT_MAX_TOKENS: u32 = 8192;

pub(super) struct Image {
    pub filename: &'static str,
    pub bytes: Vec<u8>,
}

pub(super) struct Turn {
    pub id: Uuid,
    pub images: Vec<Image>,
    transcript: String,
    max_tokens: u32,
    streaming: bool,
    pub thinking: bool,
}

pub(super) fn validate(
    request: &GenerationRequest,
    route: &RequestRoute,
) -> Result<(), ProxyError> {
    if route.provider != CLAUDE_WEB_PROVIDER
        || route.options != RouteOptions::Standard
        || !route.model.starts_with("claude-")
        || route.model.len() > 128
        || !route
            .model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(ProxyError::invalid(
            "Claude Web requires a canonical Claude model",
        ));
    }
    if request.purpose == RequestPurpose::ActionReview || request.output_format.is_some() {
        return Err(ProxyError::invalid(
            "Claude Web does not support structured output or action review",
        ));
    }
    if matches!(
        request.tool_choice,
        ToolChoice::Required | ToolChoice::Named(_)
    ) || (request.tool_choice == ToolChoice::Auto && !request.tools.is_empty())
    {
        return Err(ProxyError::invalid(
            "Claude Web does not support client tool definitions or tool choice",
        ));
    }
    Ok(())
}

impl Turn {
    pub fn prepare(request: &GenerationRequest) -> Result<Self, ProxyError> {
        let mut transcript = String::new();
        append(&mut transcript, request.system.trim())?;
        let mut images = Vec::new();
        let mut last_role = None;
        for message in &request.messages {
            for content in &message.content {
                match content {
                    Content::Text(text) if !text.trim().is_empty() => {
                        if !transcript.is_empty() {
                            let separator = if last_role == Some(&message.role) {
                                "\n"
                            } else {
                                match message.role {
                                    Role::User => "\n\n\x08Human: ",
                                    Role::Assistant => "\n\n\x08Assistant: ",
                                    Role::System => "\n\n",
                                }
                            };
                            append(&mut transcript, separator)?;
                        }
                        append(&mut transcript, text.trim())?;
                        last_role = Some(&message.role);
                    }
                    Content::Image { media_type, data } => {
                        if images.len() == MAX_IMAGES {
                            return Err(ProxyError::invalid(
                                "Claude Web accepts up to 16 images per request",
                            ));
                        }
                        images.push(Image::decode(media_type, data)?);
                    }
                    Content::Text(_) | Content::Thinking { .. } => {}
                    _ => {
                        return Err(ProxyError::invalid(
                            "Claude Web requires text and image message history",
                        ));
                    }
                }
            }
        }
        if transcript.is_empty() && images.is_empty() {
            return Err(ProxyError::invalid("Claude Web requires text or an image"));
        }
        let thinking = match request.effort {
            Some(ReasoningEffort::None) => false,
            Some(_) => true,
            None => request.thinking,
        };
        Ok(Self {
            id: Uuid::new_v4(),
            images,
            transcript,
            max_tokens: request.max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            streaming: request.stream,
            thinking,
        })
    }

    pub fn encode(&self, model: Option<&str>, files: &[Uuid]) -> Result<Vec<u8>, ProxyError> {
        #[derive(Serialize)]
        struct Attachment<'a> {
            extracted_content: &'a str,
            file_name: &'static str,
            file_type: &'static str,
            file_size: usize,
        }

        #[derive(Serialize)]
        struct Completion<'a> {
            prompt: &'static str,
            attachments: [Attachment<'a>; 1],
            files: &'a [Uuid],
            #[serde(skip_serializing_if = "Option::is_none")]
            model: Option<&'a str>,
            max_tokens_to_sample: u32,
            rendering_mode: &'static str,
            timezone: &'static str,
            tools: [(); 0],
        }

        let payload = Completion {
            prompt: "",
            attachments: [Attachment {
                extracted_content: &self.transcript,
                file_name: "paste.txt",
                file_type: "txt",
                file_size: self.transcript.len(),
            }],
            files,
            model,
            max_tokens_to_sample: self.max_tokens,
            rendering_mode: if self.streaming { "messages" } else { "raw" },
            timezone: "America/New_York",
            tools: [],
        };
        encode_bounded(&payload, MAX_REQUEST_BYTES).ok_or_else(size_error)
    }
}

impl Image {
    fn decode(media_type: &str, data: &str) -> Result<Self, ProxyError> {
        let filename = match media_type {
            "image/png" => "image.png",
            "image/jpeg" => "image.jpg",
            "image/gif" => "image.gif",
            "image/webp" => "image.webp",
            _ => {
                return Err(ProxyError::invalid(
                    "Unsupported Claude Web image media type",
                ));
            }
        };
        let bytes = STANDARD
            .decode(data)
            .ok()
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| ProxyError::invalid("Invalid Claude Web base64 image"))?;
        Ok(Self { filename, bytes })
    }
}

fn append(transcript: &mut String, text: &str) -> Result<(), ProxyError> {
    if transcript.len().saturating_add(text.len()) > MAX_REQUEST_BYTES {
        return Err(size_error());
    }
    transcript.push_str(text);
    Ok(())
}

fn size_error() -> ProxyError {
    ProxyError::invalid("Claude Web request exceeds 32 MiB or cannot be encoded")
}
