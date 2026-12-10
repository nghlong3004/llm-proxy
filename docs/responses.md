# Codex CLI over OpenAI Responses

`POST /v1/responses` accepts full transcripts. Set `stream: true` for HTTP SSE;
otherwise the proxy collects the same generation into one JSON response. Use the
loopback address with `/v1` as the client base URL. The listener has **no client
authentication**. Do not expose it publicly or use client session headers as
credentials. The outbound request uses proxy-owned Codex OAuth.

Anthropic Messages remains available on `/v1/messages`. Both routes share the
32-request admission pool. Codex is the only outbound inference provider;
Antigravity and Claude Web account administration is separate from serving.

## Tested CLI profile

Target starting checkout: `fbfba2ccbfa7d6c7c7113c04e84564d5f1f1495e`.
The requested older baseline `4dfee210c8c82fb783d72cafe22b2e4d2b982544` was not
present in the local Git objects; no checkout was reset. Reference:
[`vayungodara/cliproxy-rs@5c64274a6fb47544316c5e43bd4a70ff49296e06`](https://github.com/vayungodara/cliproxy-rs/tree/5c64274a6fb47544316c5e43bd4a70ff49296e06),
inspected read-only. Client: **Codex CLI 0.175.0**, pinned to its Responses HTTP path.

```toml
model = "gpt-5.5"
model_provider = "llm_proxy"
model_catalog_json = "/absolute/path/to/models.json"

[model_providers.llm_proxy]
name = "llm-proxy"
base_url = "http://127.0.0.1:18765/v1"
wire_api = "responses"
supports_websockets = false
requires_openai_auth = false
request_max_retries = 0
stream_max_retries = 0

[features]
multi_agent = false
```

Use the Codex `rust-v0.175.0` [catalog](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/models-manager/models.json)
with just the `gpt-5.5` entry and `supports_search_tool` changed to `false`,
or generate the smoke test's restricted profile. Keeping that entry's
`apply_patch_tool_type = "freeform"` enables native custom patches. The stock
catalog and multi-agent feature otherwise introduce `tool_search` and namespace
items, which this release rejects. The pinned profile uses a configured model;
no discovery GET was observed. `/v1/models` is an OpenAI-style list, not a native
Codex capabilities catalog. Config keys are documented in the [official
reference](https://developers.openai.com/codex/config-reference/) and the [pinned
schema](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/config.schema.json).
Increasing client retries can create new HTTP requests, each with a fresh proxy budget.

### Isolated reproduction

```sh
cargo build --offline --locked
unshare -Urn sh -c 'ip link set lo up && exec python3 -I scripts/check-codex-responses.py --binary target/debug/llm-proxy'
```

The smoke uses fresh Codex home, workspace, proxy state, a synthetic credential,
and random loopback ports in a network namespace. It drives a local fixture read,
freeform patch, post-patch command, and final turn. The proxy never executes tools.
This is a mock-upstream check, not authorization to test a real account. `--stub-only`
checks the CLI against a local wire stub without testing the proxy.

## Field and capability matrix

| Field / feature | Initial contract |
| --- | --- |
| `model` | Configured canonical route; the response returns the requested model name. Native Responses requires non-Lite Codex. |
| `input`, `instructions` | String input becomes one user message. Ordered items preserve message roles (system/developer/user/assistant), text/refusals, call/result IDs, summaries and eligible signed reasoning state. Instructions are separate. |
| `tools`, `tool_choice` | Flat function declarations with JSON schema and optional strictness; custom tools with text or Lark/regex grammar. `auto`, `none`, `required`, or a matching named function/custom tool. Namespaces, hosted tools and other choice modes are not supported. |
| Tool calls and results | JSON object arguments remain strings on the wire; custom input is raw text. Results are strings and must match a prior call's ID and type. No server execution. |
| `parallel_tool_calls` | Preserved; output indexes identify interleaved items. |
| `text` | Plain text, verbosity and JSON-schema format; schema and strictness are forwarded without legacy rewriting. |
| `reasoning`, `include` | Validated effort and summary setting. Only `reasoning.encrypted_content` is supported in `include`; clients receive a proxy-signed envelope in that field, not upstream ciphertext. |
| `max_output_tokens`, sampling | Explicitly rejected for this backend. |
| `stream`, `store`, continuation | Either delivery mode; only `store: false` or omitted. Full transcript only; `previous_response_id`, conversation IDs and stored items unsupported. |
| `prompt_cache_key`, `client_metadata` | Bounded cache key is a cache hint, not affinity or authentication. Advisory client metadata is accepted but ignored and not forwarded. |
| Unknown fields and encodings | Unsupported semantic fields are rejected. Only identity `application/json` is accepted; no compressed input, remote images, files or other multimodal parts. |

The mock CLI smoke verifies selected tools, encrypted reasoning replay and plain
text. Matrix entries describe the implemented interface; they do not certify live
backend capabilities or account/model availability. Limits: 32 MiB upload and re-encoded native request, 30 s
upload timeout, 8 MiB upstream SSE framing, 16 MiB retained output, 4,096 output
indexes/items, 1 MiB per tool input, 12 MiB per signed reasoning envelope.
Native transcripts bypass tool-result compaction, including with that filter enabled.

## Recovery, ownership and telemetry

1. Admission, decode, route/capability validation, and account selection precede
   inference. The provider/model does not change on recovery. Dispatch counts
   include the same-account resend after a definite HTTP 401; OAuth operations
   are separate from inference. Reqwest automatic retries are disabled.
2. `[recovery]` defaults: 64 account selections (1–64), 128 inference sends
   (1–128), 300 seconds until semantic commitment (1–3600). The legacy 64
   selections could each send twice. The deadline covers in-flight pre-output work
   even when upstream sends nothing. Post-commit, existing provider I/O limits apply.
3. Codex handshake metadata is reduced to private Ping/identity, not a bootstrap
   replay signal. Application commits on its first non-Ping/non-quota event. The
   Responses HTTP route primes to that same event before sending headers; no
   early heartbeat commits HTTP 200. Before commitment HTTP failures are JSON.
   After commitment, failures terminate SSE as `response.failed`; a real incomplete
   terminal stays incomplete. EOF without a terminal is not success.
4. Confirmed quota, definite credential rejection, and account replacement are
   the only account-switch cases. Generic 429, permissions, 5xx and uncertain
   transport failures do not exhaust accounts or trigger retry. Retry-After is
   surfaced when supported; the proxy does not sleep/retry generic failures. A
   disconnect drops inference and waits; dispatched refresh persistence continues.
5. Explicit Responses identity is the first valid `thread-id`, `thread_id`,
   `session-id`, `session_id`, in that order. IDs are 1–256 ASCII identifier
   characters. A fork with a distinct thread ID starts without affinity; using
   the same ID shares affinity. Turn metadata, window IDs and cache keys do not
   infer inheritance or merge sessions. Bindings are bounded and process-local
   per store, canonical route and session: up to 1,024 bindings, with a 30-minute
   sliding expiry refreshed after successful turns. Account identity includes
   generation, user and workspace. Explicit manual account selection invalidates
   old affinity. Optional publication is bounded to 100 ms and skips a busy store.
6. Signed reasoning is independently checked against the selected account,
   generation, canonical model and reasoning item ID. Mismatch, key rotation or
   replacement requires resending without encrypted reasoning. The key persists
   in private proxy state, so a matching envelope can survive restart even though
   affinity does not. Envelopes do not have a separate time-to-live; expiry of
   affinity does not authorize replay with a different login.

Request/attempt records contain route, classified outcomes, retry eligibility,
commitment and elapsed time, and terminal usage. Codex records observed first
body bytes after headers separately from the first semantic event; unsupported
stages are not measured. Prompts, arguments/results, metadata headers, raw error
bodies, credentials and reasoning envelopes are not logged.

## Reference adaptations and follow-ups

| Work package | Reference symbols (pinned above) | Decision and target | Verification |
| --- | --- | --- | --- |
| A, D: protocol/priming | `cpa-server/openai.rs::{responses, ResponsesSse}`, `cpa-exec/codex_response.rs::Gate` | Adapt pre-header errors and request-local lifecycle in `adapters/inbound/http/responses` (new); no replay window merely because text is not visible. | PASS: shared admission, pre-/post-commit errors, silent upstream deadline and malformed same-chunk SSE. |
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

Next compatibility milestone: test native buffered `/v1/responses/compact` only
if a supported CLI workflow needs it, with its own ownership and replay contract.
Proxy summarization, WebSockets, stored continuation, Chat Completions, and
advanced routing are separate milestones.

[Architecture](architecture.md) · [Outbound Codex setup](codex.md) · [Verification checkpoint](implementation-progress.md)
