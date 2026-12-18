//! One upstream socket per client socket. A checked-out connection is dropped
//! on cancellation or failure and can only be reused after a successful terminal.
use super::{quota, stream::NativeRelay};
use crate::{
    domain::{EventStream, error::ProxyError},
    ports::llm_provider::DispatchBudget,
};
use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderValue},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{Mutex, Semaphore},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Error, Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const MAX_FRAME: usize = 32 * 1024 * 1024;

#[derive(Clone, Default)]
pub(crate) struct Session(Arc<Mutex<Option<Connection>>>);

#[derive(PartialEq, Eq)]
pub(crate) struct Binding {
    pub account: String,
    pub generation: String,
    pub model: String,
    pub requested_model: String,
    pub lite: bool,
}

pub(crate) struct Connection {
    socket: Socket,
    headers: HeaderMap,
    binding: Binding,
    previous: Option<String>,
}

fn missing_previous() -> ProxyError {
    ProxyError::validation(
        "Use the last response on this connection, model and login, or send full input",
    )
    .with_code("previous_response_not_found")
    .at("previous_response_id")
}

impl Session {
    pub(crate) async fn continuation_lite(&self, id: &str) -> Result<bool, ProxyError> {
        self.0
            .lock()
            .await
            .as_ref()
            .filter(|c| c.previous.as_deref() == Some(id))
            .map(|c| c.binding.lite)
            .ok_or_else(missing_previous)
    }

    pub(crate) async fn checkout(
        &self,
        url: &str,
        mut headers: HeaderMap,
        binding: Binding,
        previous: Option<&str>,
        request_id: &str,
    ) -> Result<Connection, ProxyError> {
        let cached = self.0.lock().await.take().filter(|c| c.binding == binding);
        if previous.is_some() && previous != cached.as_ref().and_then(|c| c.previous.as_deref()) {
            return Err(missing_previous());
        }
        if let Some(connection) = cached {
            tracing::debug!(event = "upstream_websocket_reused", request_id);
            return Ok(connection);
        }
        let url = url
            .strip_prefix("https://")
            .map(|s| format!("wss://{s}"))
            .or_else(|| url.strip_prefix("http://").map(|s| format!("ws://{s}")))
            .ok_or_else(|| ProxyError::invalid("Invalid Codex endpoint scheme"))?;
        let mut request = url
            .into_client_request()
            .map_err(|_| ProxyError::invalid("Invalid Codex WebSocket URL"))?;
        headers.remove("accept");
        headers.remove("content-type");
        headers.insert(
            "openai-beta",
            HeaderValue::from_static("responses_websockets=2026-02-06"),
        );
        request.headers_mut().extend(headers);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME))
            .max_frame_size(Some(MAX_FRAME))
            .max_write_buffer_size(MAX_FRAME + 1024);
        let start = std::time::Instant::now();
        let (socket, response) = timeout(
            Duration::from_secs(15),
            connect_async_with_config(request, Some(config), true),
        )
        .await
        .map_err(|_| ProxyError::transport().describe("Codex WebSocket handshake timed out"))?
        .map_err(handshake_error)?;
        tracing::info!(
            event = "upstream_response_headers",
            provider = "codex",
            transport = "websocket",
            request_id,
            upstream_status = response.status().as_u16(),
            headers_ms = start.elapsed().as_millis() as u64,
        );
        Ok(Connection {
            socket,
            headers: response.into_parts().0.headers,
            binding,
            previous: None,
        })
    }

    pub(crate) async fn submit(
        self,
        mut connection: Connection,
        payload: Bytes,
        mut relay: NativeRelay,
        budget: DispatchBudget,
        preparation: Arc<Semaphore>,
    ) -> Result<EventStream, ProxyError> {
        let text = payload
            .try_into()
            .map_err(|_| ProxyError::protocol("Invalid WebSocket request encoding"))?;
        budget.spend()?;
        timeout(
            Duration::from_secs(30),
            connection.socket.send(Message::Text(text)),
        )
        .await
        .map_err(|_| ProxyError::transport().describe("Codex WebSocket write timed out"))?
        .map_err(|_| ProxyError::transport().describe("Codex WebSocket send failed"))?;
        Ok(async_stream::try_stream! {
            loop {
                let message = timeout(Duration::from_secs(300), connection.socket.next()).await
                    .map_err(|_| ProxyError::transport().describe("Codex WebSocket idle timeout"))?;
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => Err(ProxyError::transport().describe("Codex WebSocket interrupted before completion"))?,
                };
                let headers = connection.headers.clone();
                let permit = preparation.clone().acquire_owned().await
                    .map_err(|_| ProxyError::protocol("Response processing closed"))?;
                let (next, events) = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let event = serde_json::from_str(&text)
                        .map_err(|_| ProxyError::protocol("Invalid Codex WebSocket JSON"))?;
                    let events = relay.accept_with_headers(event, &headers)?;
                    Ok::<_, ProxyError>((relay, events))
                }).await.map_err(|_| ProxyError::protocol("Response processing failed"))??;
                relay = next;
                if relay.finished() {
                    connection.previous = relay.continuation_id();
                    *self.0.lock().await = Some(connection);
                    for event in events {
                        yield event;
                    }
                    break;
                }
                for event in events {
                    yield event;
                }
            }
        }.boxed())
    }
}

fn handshake_error(error: Error) -> ProxyError {
    match error {
        Error::Http(response) => {
            let body: Value = response
                .body()
                .as_deref()
                .filter(|b| b.len() <= 1024 * 1024)
                .and_then(|b| serde_json::from_slice(b).ok())
                .unwrap_or(Value::Null);
            quota::classify(
                response.status().as_u16(),
                &body,
                response.headers(),
                crate::accounts::now(),
            )
            .unwrap_or_else(|| ProxyError::protocol("Codex rejected the WebSocket upgrade"))
        }
        Error::Tls(_) => ProxyError::transport().describe("Codex WebSocket TLS handshake failed"),
        Error::Io(_) => ProxyError::transport().describe("Could not connect to Codex WebSocket"),
        _ => ProxyError::transport().describe("Invalid Codex WebSocket handshake"),
    }
}
