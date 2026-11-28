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
| `adapters/inbound/control.rs` | Private Unix socket for live provider selection |
| `adapters/inbound/http/` | HTTP parsing, admission, SSE/buffered delivery, cancellation |
| `adapters/inbound/http/anthropic/` | Anthropic Messages translation and SSE encoding |
| `adapters/outbound/codex/` | Codex client, translation, quota, reasoning, search, tokenizer |
| `adapters/outbound/agy/` | Native Antigravity client, translation, bounded stream, scoped thinking |
| `adapters/outbound/claude_web/` | Clewdr-style session verification, temporary chat, image uploads and bounded SSE |
| `adapters/outbound/{http,sse}.rs` | Shared bounded body reading and SSE JSON framing |
| `accounts/` | Filesystem repository implementations, atomic persistence, selection and leases |
| `authentication/` | Shared refresh lifecycle; separate Codex and Google OAuth wire flows |
| `config.rs`, `logging/` | Model/config registry and bounded metadata logging |

`domain/application/ports` never import adapters, bootstrap, concrete account storage
or HTTP/filesystem libraries. Neutral account/status/selection contracts and the clock
live in domain. Application depends on three synchronous repository ports (inference,
account commands, usage/reset); blocking implementations remain behind `spawn_blocking`.
Provider ports receive a narrow account identity, not the serialized registry record.
`bootstrap::http_state` composes injectable components; architecture tests guard
these dependencies. Both response modes consume the same neutral EventStream.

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
An explicit live selection takes precedence for all inference. The application
captures it once and resolves the selected provider's inbound model mapping before
account selection. The private control socket is independent of the HTTP listener.
Provider routing precedence is explicit review provider, then the effective canonical
model's provider policy, then `default_provider` until a live provider is selected.
Explicit native Claude model registrations override generic Claude-family aliases.
Provider overrides are applied before Codex service-tier suffix normalization; the
original request model remains the client-facing response identity. Token count uses
model recognition without generation capability validation. Provider-specific effort
policies are in [Codex](codex.md#model-and-execution-options) and [Antigravity](antigravity.md#current-limits-and-operational-notes).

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
  `authentication/oauth.rs` owns this lifecycle and generation-safe publication.
  `codex.rs` and `agy.rs` own their grants, wire formats and revocation semantics.
  [AGY OAuth client source and cache](antigravity.md#provenance)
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
Percentages never mark exhaustion. Reads are explicit. [Codex account API](codex.md#usage-and-quota-resets)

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
| Failover attempts / unknown-reset cooldown | 64 / 60 seconds |

Buffered bodies hold admission until consumed/dropped. Blocking closures hold permits
independently of their HTTP waiter. Byte/concurrency limits are not a process RAM cap.

State uses private atomic files and cross-process locks. Metadata logs use a 1024-record
queue and three approximately 10 MiB JSONL files; overload drops records. Request IDs
connect route, attempt and terminal events; upstream diagnostics are allowlisted.

Systemd/Docker deliver SIGINT with a 45-second grace period for refresh persistence.
Docker runs UID/GID 10001 with a named volume at `/var/lib/llm-proxy`; the image seeds
its private `state/` child through volume copy-up. Compose uses host networking
with the API listener on IPv4 loopback.
