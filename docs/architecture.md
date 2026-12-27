# Architecture

```mermaid
flowchart LR
    A["Claude Code"] -->|"POST /v1/messages"| M["Messages"]
    C["Codex CLI"] -->|"POST or WebSocket /v1/responses"| R["Responses"]
    M --> P["Resolve model and provider"]
    R --> P
    P -->|Codex| G["Select account"]
    P -->|API key| K["Normalize full history"]
    K --> H["Chat Completions HTTP/SSE"]
    S[("Private account store")] -.-> G
    G --> T["codex/messages"]
    G --> N["codex/responses"]
    T -->|"Full Responses over HTTP/SSE"| U["Codex"]
    N -->|"HTTP/SSE or dedicated WebSocket"| U
    A -->|"POST /v1/messages/count_tokens"| L["Optional provider count or local estimate"]
```

[Claude Code](inbounds/claude-code.md) needs translation in both directions.
[Codex CLI](inbounds/codex-cli.md) already speaks Responses. Each client runs
its own tools. The proxy rejects oversized input. Chat providers can opt into
[scaling older tool screenshots](reference/openai-compatible.md#tool-screenshot-history).
Direct user images and native routes retain their original data.

## Dependencies

| Module | Responsibility |
| --- | --- |
| `bootstrap/` | Wire adapters, configuration, logging and process lifecycle |
| `domain/`, `ports/` | Core types, errors and interfaces |
| `application/` | Routing, account selection, recovery, generation and quota operations |
| `adapters/inbound/cli/` | Parse commands and format output |
| `adapters/inbound/http/` | Shared admission, streaming, buffering, cancellation, models and health |
| `http/anthropic/` | Anthropic Messages, action-review detection and token counting routes |
| `http/openai/` | OpenAI Responses over HTTP/SSE and WebSocket, not Chat Completions |
| `adapters/outbound/accounts.rs` | Private account storage, leases and cross-process locking |
| `adapters/outbound/http.rs` | Bounded HTTP bodies and SSE framing |
| `adapters/outbound/token_estimator.rs` | Shared local estimates for normalized Messages |
| `logging/` | Request lifecycle and safe diagnostics |
| `adapters/outbound/logs/` | Background JSONL writer, formatting, rotation and read-only cursors |
| `application/logs.rs` | Join attempts, filter and tail request summaries through `LogRepository` |
| `adapters/outbound/openai_compatible/` | API-key transport, Chat requests and stateful JSON/SSE translation |
| `adapters/outbound/codex/` | Dispatch, account usage, quota detection and reasoning signatures |
| `codex/config.rs` | Endpoint validation, model mappings and hosted search overrides |
| `codex/models.rs` | Direct GPT ID recognition, service tiers and hosted search defaults |
| `codex/auth/` | Codex browser/device OAuth, token identity and refresh lifecycle |
| `codex/messages/` | Translate the domain message model, tools and hosted search |
| `codex/responses/` | Relay native requests and public events, manage upstream sockets |

Inbound modules own the client-facing routes and wire formats. Bootstrap supplies
both protocol adapters to the same HTTP listener. Outbound modules are organized
by dependency, not by client. The Codex adapter has two paths because translated
messages need reconstruction while native Responses must preserve item IDs and
socket continuations. Both share the same credentials and dispatch policy.

Inner layers (`domain`, `application`, `ports`) never import adapters, bootstrap,
Axum or reqwest. Move blocking work to `spawn_blocking` and hold permits until it finishes.

## Adding an outbound provider

Implement `Provider` under `adapters/outbound/<provider>/` and register it in
`bootstrap`. Keep auth, endpoint defaults and wire formats in the provider.
Expose typed settings under `[providers.<provider>]` and supply any `ModelRules`
when composing the routing policy. The application sees routing data and recovery
limits, not the file configuration or provider URLs. Reject unsupported protocols
in `validate_request` before leasing an account. Implement `websocket_session`
for providers that support it.

## Provider selection

Bootstrap builds a routing policy per provider from its own model map and
the direct IDs registered by all providers. The [use command](reference/cli.md#switch-providers)
persists the selected name under a cross-process lock with atomic replacement.
Conversation and classifier preferences use separate files. Each request reads
only the selection for its purpose and keeps that snapshot through retries.
Standalone Codex conversations skip the lookup. Review requests still check
for a saved classifier so a removed provider cannot silently redirect a review.

## Compatible dispatch

Bootstrap registers each [compatible instance](reference/openai-compatible.md)
under its configured ID. Socket registries preserve these IDs. The application
resolves the route before credential selection. API-key routes bypass account
leases, affinity, refresh and quota recovery. One lazy dispatch shares the
deadline, admission permit, shutdown signal and attempt log.

Messages already provides normalized content. For compatible Responses routes,
the inbound adapter normalizes the native envelope via ProtocolAdapter before
dispatch. Native Codex still receives its original envelope. The Chat adapter
emits GenerationEvent blocks or ordered transcript items for the existing
stream encoders and buffered accumulator. It owns no client session state.

The Messages token count endpoint validates the model and checks the configured
route for an optional API-key provider counter. Native counting stays local.
No account lease or inference dispatch is needed. The bootstrap `TokenEstimator`
supplies counts when the provider counter is unavailable. During inference,
reported usage takes precedence over estimates.

## Native Responses

- Resolve the [route](reference/configuration.md#model-routing) once. Apply the
  model and fill in an absent tier from its suffix. Set `stream: true` and
  `store: false`, and strip client metadata and credentials.
- Preserve tool declarations. Detect Lite from `additional_tools` or an empty
  warmup's protocol hint. Continuations inherit the socket format.
- Bind each continuation to its socket, last completed ID, requested and canonical
  models, account and login generation. Keep no server-side transcript.
- One idle reader per client socket handles upstream control frames and heartbeats.
  Retire failed sockets before dispatch. Only full requests can reconnect.
- The outbound adapter identifies transient WebSocket handshake errors.
  Application recovery permits client retry only with zero dispatches across
  all account selections and no output. The inbound exposes the retryable
  status to Codex CLI, which owns reconnect and transport fallback.
- Delay public handshakes until output, filter private metadata and reconcile
  terminal items. Verify encrypted reasoning against account, generation, model and item ID.
  Full input with other items can omit authenticated reasoning from another account
  when model and item ID match. The client reconstructs history after a lost continuation.
- Follow [recovery limits](reference/configuration.md#recovery). Disconnect cancels
  inference. The proxy never retries a WebSocket turn over HTTP.

## Account lifecycle

A single server locks the state directory. Account identity includes user and
workspace. Private atomic files, generation checks and tombstones protect against
stale login and refresh writes. Mutations preserve active leases. Registry locks
never span network waits. Dispatched refreshes drain during shutdown.

[Quota resets](reference/cli.md#reset-quota) reserve a request UUID before dispatch.
Only confirmed availability with matching generation and status revision can
clear exhaustion. Reset preserves preferred and revoked account state.

## Resource ownership

Each [log viewer](reference/cli.md#request-logs) owns a cursor and runs its
blocking reads separately from inference. No HTTP log endpoint is exposed.
The reader follows file identity across rotation, skips malformed records
and lines over 16 KiB, and waits for a newline before parsing a partial write.
The query retains at most 128 pending request IDs, the last 16 attempts per ID
and 1,000 matching rows. Missing events can leave gaps in a summary.

| Resource | Limit |
| --- | --- |
| Concurrent generation and token counting | 32 combined |
| WebSockets / idle / write | 8 / 300 s / 30 s |
| Body or socket message / SSE frame / retained output | 32 / 8 / 16 MiB |
| Upload / connect / upstream idle / SSE heartbeat | 30 / 15 / 300 / 15 s |
| Codex request preparation jobs / tracked refresh tasks | 32 / 64 |
| Unknown reset cooldown / shutdown grace in systemd and Compose | 60 / 45 s |
| [Metadata logs](reference/configuration.md#reading-request-logs) | 1,024 queued events, three files of about 10 MiB each |

Buffered responses retain admission until consumed or dropped. These limits
bound individual operations. Total process memory varies with workload.

## Responses implementation provenance

The original contract follows [openai/codex rust-v0.175.0](https://github.com/openai/codex/tree/e238de1bcd1053af0d24da373a37391f5dd4df63).
Request, catalog, tool and streaming behavior comes from `codex-api`, `core`,
`tools`, `protocol` and `models-manager`. See the
[CLI checks](inbounds/codex-cli.md#isolated-reproduction) for later versions.

[cliproxy-rs at 5c64274](https://github.com/vayungodara/cliproxy-rs/tree/5c64274a6fb47544316c5e43bd4a70ff49296e06)
informed stream priming, tool mapping, recovery, affinity and telemetry.
No source or fixtures were copied.
Its MIT [LICENSE](https://github.com/vayungodara/cliproxy-rs/blob/5c64274a6fb47544316c5e43bd4a70ff49296e06/LICENSE)
and [NOTICE](https://github.com/vayungodara/cliproxy-rs/blob/5c64274a6fb47544316c5e43bd4a70ff49296e06/NOTICE)
credit Vayun Godara, cliproxy-rs contributors,
and CLIProxyAPI's Luis Pater and Router-For.ME. Existing project notices remain.
