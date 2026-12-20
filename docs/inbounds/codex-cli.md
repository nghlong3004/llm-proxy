# Codex CLI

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

With `supports_websockets = true`, the CLI upgrades `GET /v1/responses`.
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
For HTTP-only networks set `supports_websockets = false`.

A terminal socket error uses outer status 400 to discourage client retries.
Read `error.status`, `error.code` and `error.upstream_status` for the cause.
Match `request_id` to [request logs](../reference/configuration.md#reading-request-logs).

## Isolated reproduction

The Linux smoke uses disposable state, a mock upstream and Codex CLI 0.175.0,
0.178.0 or 0.179.0. Add `--websocket` for both socket hops (Python `websockets` 15)
or `--code-mode` for the extra Code Mode case.
With 0.179.0 the proxy smoke also exhausts one account on a tool result and
checks the full history received by a second account. The WebSocket case
allows one CLI stream retry to reconnect and resend that history.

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
