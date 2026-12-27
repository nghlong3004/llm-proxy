//! Sequential Responses creates, with provider sessions scoped to the client socket.
use super::super::{
    AppState, MAX_BODY, Wire, admit, client_identity, decode_request, log_model, valid_identifier,
};
use crate::{
    domain::{GenerationRequest, RequestContext, error::ProxyError},
    logging::RequestLog,
    ports::protocol_adapter::ProtocolAdapter,
};
use axum::{
    extract::{
        State,
        ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

type Writer = SplitSink<WebSocket, Message>;

pub(super) async fn upgrade(
    State(mut state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // This local CLI listener has no client authentication. Reject browser origins.
    if headers.contains_key("origin") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(slot) = state.sockets.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    state.application.providers = state.application.providers.websocket_session();
    let session_id = Wire::Responses.session(&headers);
    let client = client_identity(&headers);
    ws.max_frame_size(MAX_BODY)
        .max_message_size(MAX_BODY)
        .max_write_buffer_size(MAX_BODY + 1024)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            tokio::select! {
                _ = state.application.cancelled() => {}
                _ = serve(socket, &state, client, session_id) => {}
            }
        })
}

async fn serve(
    socket: WebSocket,
    state: &AppState,
    client: (&'static str, Option<String>),
    session_id: Option<String>,
) {
    let (mut writer, mut reader) = socket.split();
    while let Ok(Some(Ok(message))) = timeout(Duration::from_secs(300), reader.next()).await {
        let text = match message {
            Message::Text(text) => text,
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => break,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let mut log = RequestLog::for_route(id.clone(), "openai_responses_ws");
        (log.client, log.client_version) = client.clone();
        let context = RequestContext {
            request_id: id,
            session_id: session_id.clone(),
        };
        let result = {
            let turn = turn(
                state,
                state.responses.clone(),
                context,
                &mut log,
                &mut writer,
                text,
            );
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    result = &mut turn => break result,
                    message = reader.next() => match message {
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        // Drop inference immediately on disconnect or overlapping creates.
                        _ => return,
                    }
                }
            }
        };
        match result {
            Ok(()) => {}
            Err(error) => {
                log.fail(&error);
                let mut frame = state.responses.encode_error(&error);
                frame["type"] = json!("error");
                // The CLI can retry over HTTP even with zero stream retries.
                // Only allow native recovery when the create was definitely never sent.
                if error.retry_before_dispatch {
                    frame["status"] = json!(error.status);
                    if let Some(seconds) = error.retry_after {
                        frame["headers"] = json!({"retry-after": seconds.to_string()});
                    }
                } else {
                    frame["status"] = json!(400);
                }
                frame["error"]["status"] = json!(error.status);
                if let Some(status) = error.upstream_status {
                    frame["error"]["upstream_status"] = json!(status);
                }
                frame["request_id"] = json!(log.id);
                if send(&mut writer, frame.to_string()).await.is_err() {
                    return;
                }
            }
        }
    }
    let _ = timeout(Duration::from_secs(2), writer.close()).await;
}

async fn send(writer: &mut Writer, text: String) -> Result<(), ProxyError> {
    timeout(
        Duration::from_secs(30),
        writer.send(Message::Text(text.into())),
    )
    .await
    .map_err(|_| ProxyError::protocol("WebSocket write timed out"))?
    .map_err(|_| ProxyError::protocol("WebSocket disconnected"))
}

fn decode(
    mut body: Value,
    adapter: &dyn ProtocolAdapter,
) -> Result<(GenerationRequest, bool), ProxyError> {
    let fields = body
        .as_object_mut()
        .ok_or_else(|| ProxyError::validation("Expected an object"))?;
    if fields.remove("type").as_ref().and_then(Value::as_str) != Some("response.create") {
        return Err(ProxyError::validation("Expected response.create").at("type"));
    }
    let generate = match fields.remove("generate") {
        Some(Value::Bool(generate)) => Some(generate),
        None => None,
        _ => return Err(ProxyError::validation("Expected a boolean").at("generate")),
    };
    if fields.entry("stream").or_insert(Value::Bool(true)) != true {
        return Err(ProxyError::validation("WebSocket requests require streaming").at("stream"));
    }
    let previous = fields
        .remove("previous_response_id")
        .filter(|v| !v.is_null());
    if previous
        .as_ref()
        .is_some_and(|id| !id.as_str().is_some_and(valid_identifier))
    {
        return Err(ProxyError::validation("Invalid response ID").at("previous_response_id"));
    }
    let mut request = decode_request(adapter, body)?;
    let native = request
        .transcript
        .as_mut()
        .ok_or_else(|| ProxyError::protocol("Missing Responses transcript"))?;
    native.body.insert("type".into(), json!("response.create"));
    if let Some(generate) = generate {
        native.body.insert("generate".into(), Value::Bool(generate));
    }
    if let Some(id) = previous {
        native.body.insert("previous_response_id".into(), id);
    }
    Ok((request, generate.unwrap_or(true)))
}

async fn turn(
    state: &AppState,
    adapter: Arc<dyn ProtocolAdapter>,
    context: RequestContext,
    log: &mut RequestLog,
    writer: &mut Writer,
    text: Utf8Bytes,
) -> Result<(), ProxyError> {
    let permit = admit(state)?;
    let mut state = state.clone();
    state
        .application
        .refresh_routing(
            Some(permit.clone()),
            crate::domain::RequestPurpose::Conversation,
        )
        .await?;
    log.stage = "request_translation";
    let config = state.application.routing.clone();
    let decoder = adapter.clone();
    let job = permit.clone();
    let (model, decoded) = tokio::task::spawn_blocking(move || {
        let _permit = job;
        let body = serde_json::from_str(&text)
            .map_err(|_| ProxyError::validation("Expected valid JSON"))?;
        Ok::<_, ProxyError>((log_model(&config, &body), decode(body, decoder.as_ref())))
    })
    .await
    .map_err(|_| ProxyError::protocol("Request decoding task failed"))??;
    log.model = model;
    let (request, generate) = decoded?;
    log.stage = "generation_preflight";
    let mut encoder = adapter.clone().stream_encoder(&request);
    let mut events = state
        .application
        .generate_for(request, context, permit.clone(), Some(adapter.clone()))
        .await?;
    log.stage = "inference";
    while let Some(event) = events.next().await {
        let event = event?;
        if event.commits_generation() {
            log.commit();
        }
        let terminal = event.completion().map(|(u, r)| (u.clone(), r.clone()));
        for (_, frame) in encoder.event(event)? {
            let text = if terminal.is_some() || frame.get("item").is_some() {
                let job = permit.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = job;
                    frame.to_string()
                })
                .await
                .map_err(|_| ProxyError::protocol("Response encoding task failed"))?
            } else {
                frame.to_string()
            };
            send(writer, text).await?;
        }
        if let Some((usage, reason)) = terminal {
            if generate {
                log.finish(&usage, &reason);
            } else {
                log.warmed();
            }
            return Ok(());
        }
    }
    Err(ProxyError::protocol(
        "Stream ended without a terminal event",
    ))
}
