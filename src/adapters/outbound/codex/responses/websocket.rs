//! One upstream socket per client socket. A checked-out connection is dropped
//! on cancellation or failure and can only be reused after a successful terminal.
use super::{quota, stream::NativeRelay};
use crate::{
    domain::{
        EventStream,
        error::{FailureKind, ProxyError},
    },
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
    sync::{Mutex, Semaphore, oneshot},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{
        Error, Message, client::IntoClientRequest, error::ProtocolError, protocol::WebSocketConfig,
    },
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const MAX_FRAME: usize = 32 * 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub(crate) struct Session(Arc<Mutex<Option<IdleConnection>>>);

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
}

// The idle reader owns the socket until checkout. Dropping the session closes
// the resume channel, so a disconnected client cannot keep a reader alive.
struct IdleConnection {
    previous: Option<String>,
    lite: bool,
    resume: oneshot::Sender<()>,
    reader: JoinHandle<Option<Connection>>,
}

impl IdleConnection {
    fn park(mut connection: Connection, previous: Option<String>) -> Self {
        let lite = connection.binding.lite;
        let (resume, receiver) = oneshot::channel();
        let reader = tokio::spawn(async move {
            match wait_for_turn(&mut connection.socket, receiver).await {
                Ok(()) => Some(connection),
                Err("session_ended") => None,
                Err(reason) => {
                    tracing::info!(event = "upstream_websocket_idle_closed", reason);
                    None
                }
            }
        });
        Self {
            previous,
            lite,
            resume,
            reader,
        }
    }

    async fn take(self) -> Option<Connection> {
        self.resume.send(()).ok()?;
        self.reader.await.ok().flatten()
    }
}

async fn wait_for_turn(
    socket: &mut Socket,
    mut resume: oneshot::Receiver<()>,
) -> Result<(), &'static str> {
    let mut deadline = Instant::now() + HEARTBEAT;
    let mut awaiting_pong = false;
    let mut requested = false;
    loop {
        tokio::select! {
            // Observe cancellation even if the peer continuously sends frames.
            biased;
            ready = &mut resume, if !requested => {
                ready.map_err(|_| "session_ended")?;
                requested = true;
            }
            _ = sleep_until(deadline) => {
                if awaiting_pong {
                    return Err("pong_timeout");
                }
                timeout(PONG_TIMEOUT, socket.send(Message::Ping(Bytes::new())))
                    .await
                    .map_err(|_| "ping_timeout")?
                    .map_err(|_| "ping_failed")?;
                awaiting_pong = true;
                deadline = Instant::now() + PONG_TIMEOUT;
            }
            frame = socket.next() => match frame {
                // Tungstenite flushes the automatic Pong on the next read.
                Some(Ok(Message::Ping(_))) => {}
                Some(Ok(Message::Pong(bytes))) => {
                    if awaiting_pong && bytes.is_empty() {
                        awaiting_pong = false;
                        deadline = Instant::now() + HEARTBEAT;
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    let _ = timeout(PONG_TIMEOUT, socket.flush()).await;
                    return Err("peer_closed");
                }
                Some(Ok(Message::Text(text))) if idle_notification(&text) => {}
                Some(Ok(_)) => return Err("unexpected_frame"),
                Some(Err(Error::Protocol(ProtocolError::ResetWithoutClosingHandshake)))
                | Some(Err(Error::Io(_) | Error::Tls(_)))
                | None => return Err("connection_lost"),
                Some(Err(_)) => return Err("protocol_error"),
            },
            // Drain queued frames (especially Close) before handing the socket back.
            _ = std::future::ready(()), if requested && !awaiting_pong => return Ok(()),
        }
    }
}

fn idle_notification(text: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Notification<'a> {
        r#type: &'a str,
    }
    text.len() <= 16 * 1024
        && serde_json::from_str::<Notification>(text).is_ok_and(|event| {
            matches!(
                event.r#type,
                "keepalive"
                    | "codex.rate_limits"
                    | "response.metadata"
                    | "codex.response.metadata"
                    | "responsesapi.websocket_timing"
            )
        })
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
            .map(|c| c.lite)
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
        let cached = self.0.lock().await.take();
        if let Some(idle) = cached
            && previous.is_none_or(|id| idle.previous.as_deref() == Some(id))
            && let Some(connection) = idle.take().await
            && connection.binding == binding
        {
            tracing::debug!(event = "upstream_websocket_reused", request_id);
            return Ok(connection);
        }
        if previous.is_some() {
            return Err(missing_previous());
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
        .map_err(|_| connection_error("Codex WebSocket handshake timed out"))?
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
        .map_err(|_| transport("Codex WebSocket write timed out"))?
        .map_err(socket_error)?;
        Ok(async_stream::try_stream! {
            loop {
                let message = timeout(Duration::from_secs(300), connection.socket.next()).await
                    .map_err(|_| transport("Codex WebSocket timed out waiting for a response"))?;
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(frame))) => {
                        // Never retain a peer-supplied close reason.
                        let code = frame.map(|frame| u16::from(frame.code));
                        Err(transport("Codex closed the WebSocket before completion")
                            .websocket_close(code))?
                    }
                    Some(Err(error)) => Err(socket_error(error))?,
                    None => Err(transport("Codex WebSocket connection lost before completion"))?,
                    Some(Ok(_)) => Err(ProxyError::protocol("Unexpected Codex WebSocket frame"))?,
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
                    let idle = IdleConnection::park(connection, relay.continuation_id());
                    *self.0.lock().await = Some(idle);
                    for event in events {
                        yield event;
                    }
                    break;
                }
                for event in events {
                    yield event;
                }
            }
        }
        .boxed())
    }
}

fn transport(message: &'static str) -> ProxyError {
    ProxyError::new(
        502,
        FailureKind::Transport,
        format!("{message}. This request was not automatically replayed."),
    )
    .describe(message)
}

fn socket_error(error: Error) -> ProxyError {
    match error {
        Error::ConnectionClosed | Error::AlreadyClosed => transport("Codex WebSocket closed"),
        Error::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            transport("Codex WebSocket I/O timed out")
        }
        Error::Io(_)
        | Error::Tls(_)
        | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            transport("Codex WebSocket connection lost")
        }
        Error::Capacity(_) => ProxyError::protocol("Codex WebSocket frame exceeds the size limit"),
        _ => ProxyError::protocol("Invalid Codex WebSocket frame"),
    }
}

fn connection_error(message: &'static str) -> ProxyError {
    let mut error = ProxyError::new(502, FailureKind::Transport, message).describe(message);
    error.retry_before_dispatch = true;
    error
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
            let status = response.status().as_u16();
            let mut error = quota::classify(
                status,
                &body,
                response.headers(),
                crate::domain::time::now(),
            )
            .unwrap_or_else(|| ProxyError::protocol("Codex rejected the WebSocket upgrade"));
            if matches!(status, 500 | 502..=504)
                && error.kind == FailureKind::Upstream
                && error.upstream_status == Some(status)
            {
                error.retry_before_dispatch = true;
            }
            error
        }
        Error::Tls(_) => connection_error("Codex WebSocket TLS handshake failed"),
        Error::Io(_) => connection_error("Could not connect to Codex WebSocket"),
        Error::Protocol(ProtocolError::HandshakeIncomplete) => {
            connection_error("Codex closed the connection during the WebSocket handshake")
        }
        _ => ProxyError::protocol("Invalid Codex WebSocket handshake"),
    }
}
