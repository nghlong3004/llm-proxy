# Architecture

Single Rust crate with hexagonal dependency boundaries:

```text
inbound adapters → application → domain + ports
outbound adapters implement ports; bootstrap composes implementations
```

| Module | Responsibility |
| --- | --- |
| `bootstrap/` | Concrete wiring, configuration, logging and process lifecycle |
| `domain/` | Neutral generation/account DTOs, clock, errors and buffered accumulator |
| `application/` | Generation preflight, routing, failover, token count, account/usage/reset use cases |
| `ports/` | Protocol/provider/routing/estimator contracts and focused account repositories |
| `adapters/inbound/cli/` | Clap parsing and output formatting |
| `adapters/inbound/control.rs` | Private Unix socket to activate the configured Codex model mappings |
| `adapters/inbound/http/` | HTTP parsing, admission, SSE/buffered delivery, cancellation |
| `adapters/inbound/http/anthropic/` | Anthropic Messages translation and SSE encoding |
| `adapters/inbound/http/responses/` | OpenAI Responses admission, buffered delivery and SSE encoding |
| `adapters/outbound/codex/` | Codex client, translation, quota, reasoning, search, tokenizer |
| `adapters/outbound/account_usage.rs` | Unsupported-telemetry adapter for legacy account types |
| `adapters/outbound/{http,sse}.rs` | Shared bounded body reading and SSE JSON framing |
| `accounts/` | Filesystem repository implementations, atomic persistence, selection and leases |
| `authentication/` | OAuth, generation-safe refresh and credential verification |
| `config.rs`, `logging/` | Model/config registry and bounded metadata logging |

`domain/application/ports` never import adapters, bootstrap, concrete account storage
or HTTP/filesystem libraries. Neutral account/status/selection contracts and the clock
live in domain. Application depends on three synchronous repository ports (inference,
account commands, usage/reset); blocking implementations remain behind `spawn_blocking`.
Provider ports receive a narrow account identity, not the serialized registry record.
`bootstrap::http_state` composes injectable components; architecture tests guard
these dependencies. Both protocols and response modes share the admission pool and consume the same type
of generation event stream. [Responses field and capability matrix](inbounds/codex-cli.md#field-and-capability-matrix)

## Request lifecycle

1. HTTP acquires admission before parsing JSON, then decodes through ProtocolAdapter.
2. Application recognizes the client model, resolves one immutable canonical route
   (provider/model/typed execution options), validates generation capabilities and
   selects the first eligible account through the inference repository.
3. Failover preserves that same route; Provider revalidates credentials/generation
   and consumes resolved options without consulting global routing again.
4. HTTP encodes events or accumulates a response. Drop cancels inference; blocking
   jobs retain work permits until completion.

When enabled, application prepares eligible tool-result text after first-account
selection and before freezing the request shared by failover attempts. Generation
and local token counting use the same deterministic, bounded strategies. They
match prior assistant calls to user results by ID without running tools or changing
wire structure. The scan is capped at 4,096 messages and 4,096 top-level blocks,
512 KiB of result text per request, and 64 KiB / 2,048 lines per result. Existing
blocking jobs own the admission permit. Action reviews and signed reasoning history
are not compacted. `src/tool_output/` owns the pure strategies shared by this
filter and the separately invoked `llm-proxy-wrap` client binary. Only the
wrapper binary owns subprocess handling; no serving or bootstrap path calls it.

Action-review detection belongs to the Anthropic adapter: non-streaming, no tools,
exact system prefix. Policy uses neutral RequestPurpose. Reviews retain transcript,
schema and requested effort but omit session/cache identity and encrypted replay;
response model identity remains the client's. Token count uses an injected estimator
and does not apply review routing. Defaults live in config, not provider code.
Codex is the only outbound inference adapter. Explicitly selecting Codex via the
private control socket activates the configured inbound model mappings. The
application captures the selection once before account selection. The original request
model remains the client-facing response identity. Token count uses model recognition
without generation capability validation. [Codex execution options](reference/configuration.md#model-routing)

## Account lifecycle

- Identity is user + workspace; selection is provider-scoped, sticky and insertion-ordered.
- Account names are unique across providers on add and rename. Name/ID resolution
  and registry mutations share a lock. Rename preserves the account generation.
- Manual account selection writes the provider's existing active entry. Each request
  reads it from the registry and uses the ordinary eligibility and failover rules.
- Login reserves a sequence before authentication. Credentials publish before registry;
  generation checks/tombstones reject stale login, refresh and quota updates.
- Remove unpublishes before deletion; re-login publishes before deleting old generations.
  Existing leases retain credentials in memory; cleanup failure does not roll back login.
- Registry locks cover atomic filesystem updates only. Account refresh locks span the
  refresh transaction, which survives client cancellation and drains on shutdown.
  `authentication/oauth.rs` owns this lifecycle and generation-safe publication;
  provider modules own their grants, wire formats and revocation semantics.
- Confirmed quota or definite credential rejection can switch accounts before output;
  removed/changed accounts can reselect before dispatch. Never replay uncertain work
  or events already emitted. Quota reset does not displace a healthy active account.
- Quota reset locks cross the repository boundary as opaque cloneable RAII guards.
  blocking journal/reconciliation jobs retain a guard until completion even if their
  async waiter is cancelled. Raw filesystem handles never enter application code.
- Legacy account-list JSON is formatted from the concrete registry at the
  bootstrap/CLI boundary, retaining operation bookkeeping without exposing it through
  application repository snapshots. Persisted state/schema and `accounts` re-exports
  remain compatible.

## Account telemetry and manual resets

The account-usage port supplies cache decoding, live reads and resets independently
of inference. Bootstrap wires implementations, the application filters providers and
bounds refresh work, and the CLI renders allowlisted DTOs. Offline status reads metadata
without loading credentials, model configuration or HTTP clients or changing eligibility.

`accounts status --refresh` explicitly uses proxy-owned OAuth and stores observed usage only
for the captured generation. Authoritative live `ordinary_usage_allowed=true` also
clears a captured quota-exhausted state via generation/status-revision checks, so
resets performed outside the proxy can be recognized manually. It never clears
NeedsLogin, changes active placement, or overwrites a newer status observation.
Missing/false availability, read errors and cached observations do not recover quota.
Percentages never mark exhaustion. Reads are explicit. [Codex account API](reference/cli.md#inspect-status)

A private atomic journal reserves the reset request UUID before dispatch. A separate
cross-process lock serializes each account's resets. An uncertain dispatch remains
pending and blocks a new key. Explicit retry reuses the recorded key.
Confirmed results survive failed follow-up reads. Only authoritative post-reset
availability can clear captured quota via generation/status-revision compare-and-set;
it never clears revoked authentication, resurrects accounts or steals active placement.

## Resource ownership

| Resource | Bound |
| --- | --- |
| Shared generation/count admission | 32; overload returns 503 |
| Input / SSE frame / retained output | 32 / 8 / 16 MiB |
| Upload / connect / upstream idle | 30 / 15 / 300 seconds |
| SSE heartbeat | 15 seconds |
| Tokenizer jobs / tracked refresh tasks | 32 / 64 |
| Default account selections / inference sends | 64 / 128 (shared across credential changes and 401 resend) |
| Default pre-output deadline / unknown-reset cooldown | 300 / 60 seconds |

Buffered bodies hold admission until consumed/dropped. Blocking closures hold permits
independently of their HTTP waiter. Byte/concurrency limits are not a process RAM cap.

State uses private atomic files and cross-process locks. Metadata logs use a 1024-record
queue and three approximately 10 MiB JSONL files; overload drops records. Request IDs
connect route, attempt and terminal events; upstream diagnostics are allowlisted.

Systemd/Docker deliver SIGINT with a 45-second grace period for refresh persistence.
Docker runs UID/GID 10001 with a named volume at `/var/lib/llm-proxy`; the image seeds
its private `state/` child through volume copy-up. Compose uses host networking
with the API listener on IPv4 loopback.

## Controlled native Responses path

The Responses adapter keeps an allowlisted, structurally validated JSON body
in `domain::NativeRequest`, with the existing shared request model and delivery
flag. The application routes, selects an account and commits on semantic output
as before. Native upstream preparation strips client metadata, applies route
and delivery policy, verifies signed reasoning ownership, and serializes under
the outbound size limit. Anthropic continues through its normalized transcript
translation; it never enters native preparation.

Ingress validates developer `additional_tools` batches without moving them.
The resolved model, never an incoming header, selects the upstream wire format.
Lite requires in-band tools and preserves batch positions. Full accepts ordinary
requests or lifts one leading batch into `tools`. It cannot safely move a later
batch ahead of prior turns. Mixed catalogs and duplicate declarations are
rejected. The pinned contract comes from `core/src/client.rs`,
`tools/src/tool_spec.rs` and `codex-api/src/common.rs`.

`NativeRelay` validates item identities, typed fragments, snapshots and resource
bounds. It emits `GenerationEvent::NativeFrame` rather than transcript blocks.
Public deltas, content-part events and hosted-search progress keep their native
boundaries. Item and response views exclude private metadata. A completed
reasoning item gets one identity-bound signature; later snapshots cannot replace
it. The tracker supplies missing `output_item.done` events from authoritative
terminal snapshots and supplies missing terminal output from tracked items.
Incomplete tool calls are not announced as finished.

Handshakes are held until semantic output, so an exhausted attempt cannot leak
its response ID. Quota data stays internal. The application handles commitment,
usage, affinity and cancellation without inspecting frame JSON. HTTP assigns
public sequence numbers and uses the same terminal object for SSE and buffered
JSON. Unknown semantic events fail closed. The Messages translator and
normalized accumulator do not process native frames.

Hosted `web_search` is a target-model opt-in on both native lanes.
The route is checked before dispatch. The proxy forwards client search controls
unchanged and validates public search items and citations; the upstream alone
performs searches and page retrieval. Opaque search payloads do not cross the
boundary. The pinned declaration and history are documented by
`tools/src/tool_spec.rs`, `protocol/src/models.rs`, and the pinned
`core/tests/suite/{web_search,items}.rs` fixtures.

Upstream headers are built from the selected proxy credential. No incoming
Authorization, Cookie, Host, connection/framing, capability or turn-metadata
headers are relayed. Native thread/session headers derive from the validated
local hint. HTTP failures use sanitized, classified status and errors rather
than preserving arbitrary upstream status or bodies. A numeric `Retry-After`
is propagated when available; after commitment errors become protocol-specific
SSE events. Usage is extracted from the terminal response; cached and reasoning
counts are not added again to input/output totals. The Anthropic path retains
its local estimate fallback; native missing usage counters default to zero.

## Responses implementation provenance

Client contract source: [`openai/codex` `rust-v0.175.0`](https://github.com/openai/codex/tree/e238de1bcd1053af0d24da373a37391f5dd4df63),
commit `e238de1bcd1053af0d24da373a37391f5dd4df63`, matching the installed CLI.
`codex-api/src/common.rs` and `core/src/client.rs` define the request;
`tools/src/{tool_spec,responses_api,tool_search}.rs`, `core/src/tools/{router,handlers/tool_search}.rs`
and `protocol/src/models.rs` define declarations and transcript items.
`codex-api/src/sse/responses.rs` consumes stream events. The bundled model
catalog is in `models-manager/models.json`; `model-provider/src/models_endpoint.rs`
selects discovery. `core/src/compact_remote_v2_attempt.rs` and the pinned
`core/tests/suite/compact_remote.rs` establish the compaction trigger and route.
The project started from `5662e51`; changes between `f7c8214` and that checkout
were documentation-only, including the moves to `docs/inbounds` and `docs/providers`.

Reference: [`vayungodara/cliproxy-rs@5c64274a6fb47544316c5e43bd4a70ff49296e06`](https://github.com/vayungodara/cliproxy-rs/tree/5c64274a6fb47544316c5e43bd4a70ff49296e06) (read-only source review).

| Work package | Reference symbols | Decision and target | Verification |
| --- | --- | --- | --- |
| A, D: protocol/priming | `cpa-server/openai.rs::{responses, ResponsesSse}`, `cpa-exec/codex_response.rs::Gate` | Adapt pre-header errors and request-local lifecycle in `adapters/inbound/http/responses`; no replay window merely because text is not visible. | PASS: shared admission, pre-/post-commit errors, silent upstream deadline and malformed same-chunk SSE. |
| B: custom tools | `cpa-translate/openai_responses.rs::ToolIndex`, `codex_responses.rs::convert`, `apply_patch_responses.rs::Bridge` | Use native tool items and exact deltas in new Codex `native_request`/`native_stream` modules and neutral domain types. No JSON patch bridge. | PASS: interleaved parallel function/custom deltas and a real CLI executing a fixture tool loop against a mock backend. |
| C, E: recovery/health | `cpa-server/{dispatch,scheduler}.rs::{run_routed, Policy, reserve_probe}` | Adapt independent iteration/dispatch bounds in `application/account_failover.rs`; reject permissive generic retry and model rotation. Keep existing confirmed account-wide quota; defer model cooldowns and probes absent provider evidence. | PASS: single dispatch budget across 401 refresh, generic 429 does not exhaust quota, and post-commit faults do not replay. |
| F: sessions | `cpa-server/{session,affinity}.rs::{resolve, Key}` | Adapt bounded TTL and invalidation with local state and generation ownership. Defer aliases and derived prefix matching. | PASS: eligibility, expiry, thread separation, manual selection and stale publication tests. |
| G: reasoning | `cpa-exec/codex_replay.rs::Cache`, `openai.rs::compact` | Reuse target signer, not a replay cache or fixed-key capsule. Native compaction is not the legacy low-effort hint or the tool-output text compactor. | PASS: synthetic signed reasoning replay through the pinned CLI. Live backend not exercised. |
| H: bounds/discovery | `cpa-server/openai.rs::decode_body`, `codex_models.rs::response` | Identity HTTP with admission before decode, no permissive compressed fallback and no synthesized Codex catalog. No WebSocket or stored continuation. | PASS: identity body/tool bounds, compression rejection, configured CLI model and HTTP-only smoke. |
| I: telemetry | `cpa-server/usage_record.rs::{Record, Timings, Tracker}` | Extend target metadata logs and attempt lifecycle; no raw fields or synthetic timing stages. | PASS: metadata and one terminal request/attempt record tests. |

The reference provided implementation patterns; no source or fixtures were copied.
Its MIT [LICENSE](https://github.com/vayungodara/cliproxy-rs/blob/5c64274a6fb47544316c5e43bd4a70ff49296e06/LICENSE)
and [NOTICE](https://github.com/vayungodara/cliproxy-rs/blob/5c64274a6fb47544316c5e43bd4a70ff49296e06/NOTICE)
credit Vayun Godara, cliproxy-rs contributors,
and CLIProxyAPI's Luis Pater and Router-For.ME. Existing project notices remain.
