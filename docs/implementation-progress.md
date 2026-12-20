# Current checkpoint

Version 0.2.1 locks pin-project-lite 0.2.19 and the serde crates at 1.0.230.
The [installation guide](installation.md#updating-and-rollback) covers editing
the active config on native systems and in the Compose volume.

The application resolves aliases, model policies and review overrides. Codex
owns endpoint defaults, direct GPT ID recognition, tier suffixes and search model
selection. The [nested provider settings](reference/configuration.md#codex-endpoints)
are optional; legacy flat endpoint keys still load. The catalog lists configured
models and aliases only, not every directly usable GPT ID.

HTTP inbounds are grouped by protocol family: `anthropic/` owns Messages and
counting, `openai/` owns Responses and its client WebSocket. The shared HTTP
listener requires both adapters. Persistence and bounded HTTP/SSE framing are
outbound adapters. Codex owns OAuth, translation and native relay. [Login](reference/cli.md#add-or-renew)
is Codex-only. Startup checks configured providers against the provider registry.

[Codex CLI](inbounds/codex-cli.md) relays native Responses over HTTP/SSE or
WebSocket. Native requests preserve explicit `service_tier` values. Idle upstream
sockets answer Pings and use a 30 s heartbeat with a 5 s Pong timeout. A lost
socket requires full input to reconnect. Transient upstream handshake failures
allow native Codex CLI retry only with zero inference dispatches across all
selected accounts and no output. Codex CLI controls backoff and HTTP fallback
with WebSocket enabled. A failed write or a close after submission remains
terminal even before the first output.
[Claude Code](inbounds/claude-code.md) translates Messages to full Responses.
Both paths preserve tool output. The [examples](installation.md#configuration-examples)
use `gpt-6.3-astra` directly in Codex and via Opus in Claude Code.
Serving requires no default model. Unmapped Claude families return HTTP 400.

## Codex quota failover

Native full requests with other input now omit signed reasoning from other
accounts after validating the model and item ID. Invalid signatures and stale
logins on the selected account still fail. Codex CLI owns reconnect and
full input recovery after `previous_response_not_found`. Messages keeps its
existing summary fallback.

## Local token estimates

Bootstrap supplies a provider-independent byte estimate for Messages. Counting
validates model recognition without requiring a provider, account or network.
Codex uses it for initial Messages input usage, missing input usage and hosted
search output. Native Responses still relies on upstream usage.

## Request logs

[Request logs](reference/cli.md#request-logs) join dispatch, attempt and terminal
records by request ID. The reader follows the retained JSONL files across
rotation. The application filters before taking the last N matching requests.
The CLI owns table and JSON presentation. No server endpoint or database is
required. Account names are resolved locally when opening the viewer.
Older records may omit client, actual model or WebSocket close code. The
writer discards close reason text and records numeric codes when available.

## Verification

| Check | Result |
| --- | --- |
| Rust | PASS. Formatting, strict Clippy, 270 tests including ignored loopback contracts and locked release build. |
| WebSocket recovery | PASS. Isolated Codex CLI 0.179.0 recovered after an upstream upgrade returned 503. With repeated upgrade failures and default client settings, the CLI completed over HTTP with one inference dispatch. The interactive TUI displayed the answer after a transient failure. Loopback contracts cover connection loss, Retry-After, 403, 429 and a failed upgrade after quota reselection. |
| Viewer | PASS. Offline historical records, filters, interleaved attempts, follow during rotation and restart without duplicate IDs. |
| Docker | PASS for the request viewer before the handshake change. Compose config, image build and isolated smoke including Docker log retention. Disposable volume removed. |
| Codex CLI | PASS. 0.179.0, isolated loopback HTTP and WebSocket, two-account quota recovery, native client detection, close code 1011 before and after output, one dispatch per dropped stream and private reason exclusion. |
| Direct Codex comparison | Mock upstream. An early or partial WebSocket close caused a new create without the proxy. Repeated closes exhausted five retries then switched to HTTP. Closing after an output item completed produced duplicate messages. Through the proxy the dispatched request failed once. A separate resume succeeded. |
| Claude Code | PASS. 2.1.352 against a mock upstream. Interactive /context made 36 successful counts. Conversation requests showed the alias mapping. Follow-up chat succeeded and a classifier failure denied execution. |
| Resource smoke | PASS. Eight workers for 15 s. RSS 11.18 MiB cold, 11.23 after one count, 23.78–54.73 sampled under load. A near-limit request peaked at 209.18 MiB with 178.63 after 30 s idle. |

## Earlier checks

| Check | Result |
| --- | --- |
| Native install | PASS. Rust 1.100.0 installed 0.2.1 in a temporary root without warnings. Health and model catalog verified after a config edit and restart on loopback. |
| Installation guide | PASS. Local links, shell syntax, JSON and TOML examples, Compose config. |
| Docker editor | PASS. First use and repeat edits persisted aliases across automatic restarts in a disposable Compose project using the existing local image. |
| Live Codex CLI | PASS. 0.179.0 with `gpt-6.3-astra` on HTTP and WebSocket. Two real accounts and live inference, with a pre-dispatch quota error injected on the tool result in a disposable registry. Both full requests carried signed reasoning, the call and its result. The second account returned the expected answer. |
| Direct live HTTP probes | The first account could not use `gpt-5.5`. A minimal `gpt-6.3-astra` request returned HTTP 400. The native CLI requests above succeeded. |

## Follow-up

- No authenticated provider tests were run for the viewer or handshake recovery.
  Earlier builds did not record close codes for two observed disconnects.
  Check `llm-proxy logs --errors -v` for the numeric code on a future failure.
- With authorization, check a live Codex continuation after an idle interval.
- Natural quota exhaustion was not exercised. The live test used an injected
  `usage_limit_reached` signal to avoid draining an account.
- Profile JSON allocations on large messages if peak RSS remains a concern.
