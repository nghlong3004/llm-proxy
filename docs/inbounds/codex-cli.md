# Codex CLI

For API-key routes use the [separate HTTP client configuration](../reference/openai-compatible.md#verify-and-troubleshoot).
The Codex OAuth setup below applies only to native Codex upstreams.

1. [Start the proxy](../installation.md) with a signed-in Codex account.
2. Merge the model and provider settings from
   [config.toml.example](../config/.codex/config.toml.example) into
   `~/.codex/config.toml` or `$CODEX_HOME/config.toml`. Use
   `http://127.0.0.1:18765/v1` and keep the listener on loopback.
3. Start `codex` and select a model your account supports. The example uses
   `gpt-6.3-astra`. [Versioned GPT IDs](../reference/configuration.md#model-routing)
   work directly, even without an alias in the proxy config.

The example enables WebSocket and live hosted search. Set `web_search` to
`"cached"`, `"live"` or `"disabled"` in the [client configuration](https://developers.openai.com/codex/config-reference/).
Codex runs hosted searches. The CLI runs local tools.

## Native Responses

`POST /v1/responses` accepts a full transcript and returns JSON or SSE.
The proxy preserves native tool schemas, arguments, results and options.
Codex validates the tools and any client-supplied `service_tier`. The proxy
applies the [model suffix](../reference/configuration.md#model-routing) only
when the tier is absent. It controls credentials, model, streaming and storage.

- **Full** uses top-level `tools`. **Lite** carries `additional_tools` in `input`.
  The client request determines the format. An empty WebSocket warmup can signal Lite.
- Stored responses, HTTP continuation and remote compaction are unsupported.
  Start a new conversation if the client requests compaction.
- The proxy replays encrypted reasoning only for the same account, login generation,
  model and item ID. When the selected account changes, it omits verified reasoning
  items from other accounts in full requests that also contain other input.
  Messages, tool calls and tool results retain their original order.
  Invalid signatures, mismatched models or item IDs, and stale logins on the selected
  account still return `incompatible_reasoning_state`.

## WebSocket

Keep `supports_websockets = true` as in the example. The CLI upgrades
`GET /v1/responses` and handles reconnects without an extra proxy setting.
The proxy opens a dedicated upstream socket on the first `response.create`.
It forwards warmups and sequential turns without replaying failures over HTTP.

Between turns the proxy answers upstream Pings and sends a Ping after 30 seconds
of idle time. A missing Pong retires the socket after 5 seconds. The next full
request can open a new upstream connection.

Use the last completed `previous_response_id` on the same socket, model and login.
Continuations keep the original format. If the original connection is gone, the
proxy returns `previous_response_not_found`. This also happens when quota exhaustion
moves a continuation to a different account. The client must send full input to
resume. Codex CLI 0.179.0 did so automatically in isolated quota tests.

### Connection failures

If the upstream handshake times out, loses its connection, fails TLS or returns
HTTP 500, 502, 503 or 504, the proxy can return a retryable WebSocket error
with outer status 502. This requires zero inference dispatches across all
account selections for the request and no committed output. The CLI controls
backoff, reconnects and HTTP fallback. A numeric `Retry-After` is forwarded on
retryable handshake errors.

After a write begins, the proxy uses outer status 400 for transport errors
to discourage automatic replay, even if no output arrived.
Read `error.status`, `error.code` and `error.upstream_status` for the cause.
Match `request_id` to [request logs](../reference/configuration.md#reading-request-logs).
If the upstream closes a stream mid-turn, `llm-proxy logs --errors -v`
shows whether output was committed and the numeric WebSocket close code when
available. Close reason text is discarded. The proxy never replays a dispatched
turn after a transport failure. Check any tool effects before asking the CLI to continue.

Codex CLI 0.179.0 treats a direct WebSocket close before completion as a
[stream error](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/codex-api/src/endpoint/responses_websocket.rs#L1319-L1323).
Its [retry loop](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/core/src/responses_retry.rs#L177-L205)
can submit the request again even after partial output. In isolated tests,
repeated closes caused five WebSocket retries by default, followed by HTTP.
Setting `stream_max_retries = 0` still allowed the switch to HTTP. Even when
`committed=false`, a sent request may already be running upstream.

## Isolated reproduction

The Linux smoke uses disposable state, a mock upstream and the installed Codex CLI.
It reports the CLI version and checks the wire behavior on every release.
With multi-agent mode disabled, Tool Search may be present or absent. Its
declaration must stay consistent across requests and match the schema when present.
Add `--websocket` for both socket hops (Python `websockets` 15)
or `--code-mode` for the extra Code Mode case.
The proxy smoke also exhausts one account on a tool result and
checks the full history received by a second account. WebSocket checks cover
native recovery after a rejected upgrade and a single dispatch when the
upstream closes before or after the first text delta.

```sh
cargo build --release --locked
unshare -Urn sh -c 'ip link set lo up && exec python3 -I scripts/check-codex-responses.py --binary target/release/llm-proxy'
```

## Authorized live reproduction

Only run with permission to spend real quota. The temporary gateway uses the
existing account store. Refreshes and quota updates persist.

```sh
cargo build --release --locked --example codex-live-gateway
python3 -I scripts/check-codex-live.py --allow-live \
  --state-dir "$HOME/.local/state/llm-proxy" --model MODEL_ID
```

`--client-model ID` selects the CLI profile. Exit 2 means blocked or inconclusive.
