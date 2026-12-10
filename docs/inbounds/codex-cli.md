# Codex CLI inbound (OpenAI Responses)

The proxy accepts full transcripts at `POST /v1/responses`. It returns buffered
JSON by default or HTTP server-sent events (SSE) with `stream: true`. This is a
subset of OpenAI Responses, not the Chat Completions API. It does not expose a
WebSocket, a Responses compaction endpoint, or stored continuation.

The tested client is **Codex CLI 0.175.0** with its bundled model catalog and
WebSocket disabled, against a synthetic upstream. Its local tools execute in the CLI, not in the proxy. The
listener is unauthenticated and loopback-only by default; there is no client
key to generate. The proxy owns the upstream Codex OAuth credentials.

## Set up the proxy

Follow [installation](../installation.md) and sign in to a [Codex
subscription account](../providers/codex.md#sign-in) in the same state directory
that the server will use. Choose an account-accessible, **non-Lite** model.
For the pinned CLI profile below, use this minimal proxy `<state-dir>/config.toml`:

```toml
default_model = "gpt-5.5"
```

Start it with `llm-proxy serve` or
`llm-proxy --state-dir /absolute/path/to/state serve`. No separate config flag or
client token is needed. Compose users should set the example `LLM_PROXY_MODEL`
to `gpt-5.5` if they want the Compose default to match, and use the Compose port
in the client URL. Explicit `model: "gpt-5.5"` remains an explicit request model.

## Configure Codex CLI

Use the client's `~/.codex/config.toml` (or `$CODEX_HOME/config.toml` when
`CODEX_HOME` is set). The client base URL **includes `/v1`**, but not
`/responses`. A separate `CODEX_HOME` keeps this setup from replacing your
regular Codex settings:

```sh
export CODEX_HOME="$HOME/.codex-llm-proxy"
install -d -m 700 "$CODEX_HOME"
```

Add this profile to `$CODEX_HOME/config.toml`. Do not duplicate tables when
merging settings. Adjust the port to match your proxy.

```toml
model = "gpt-5.5"
model_provider = "llm_proxy"
web_search = "disabled"

[model_providers.llm_proxy]
name = "llm-proxy"
base_url = "http://127.0.0.1:18765/v1"
wire_api = "responses"
supports_websockets = false
requires_openai_auth = false
request_max_retries = 0
stream_max_retries = 0

```

The bundled `gpt-5.5` catalog keeps native freeform `apply_patch` and advertises
client-side Tool Search. No custom catalog or multi-agent override is required
for this profile. The sample keeps the separate hosted search tool disabled until
an eligible model route is configured. The tested profile does not need `env_key`.
`/v1/models` lists recognized IDs in OpenAI format; it is **not** the Codex
capabilities catalog and should not be used as `model_catalog_url`. No discovery
GET was observed for this profile. See the [Codex settings reference](https://developers.openai.com/codex/config-reference/)
and [pinned config schema](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/config.schema.json).
Increasing client retries can start new HTTP requests, each with its own proxy budget.

## Routing

Keep a model ID in the client's bundled catalog, then map the ID in the proxy's
`config.toml` if you want a different upstream target. Leave the client on
`model = "gpt-5.5"` and replace `YOUR_UPSTREAM_MODEL` below with a model your
account can access:

```toml
[aliases]
"gpt-5.5" = "YOUR_UPSTREAM_MODEL"

[model_mappings.codex_cli]
"gpt-5.5" = { codex = "YOUR_UPSTREAM_MODEL" }

[models."YOUR_UPSTREAM_MODEL"]
responses_lite = false
```

`[aliases]` applies in startup routing. The exact mapping applies after
`llm-proxy use codex` (use the same state directory as the server); it takes
precedence over the built-in ID. The group name `codex_cli` is organizational,
not an inbound filter. Neither table changes the client's capabilities catalog.
The `use` command does not reload TOML. An in-flight request keeps its route;
account reselection is subject to the [recovery policy](#recovery-ownership-and-telemetry).
Manual `accounts use` affects new requests and invalidates old session affinity.
Keeping `gpt-5.5` as the client label retains the bundled tool profile used by
the smoke test. See [the example configuration](../../config.example.toml) and
[routing precedence](../reference/configuration.md#model-routing).

## Hosted web search (optional)

Only opt in if your upstream model and account support the hosted `web_search`
tool. In the **proxy's** config, enable it on the resolved target. The example
below assumes `gpt-5.5` is not mapped; otherwise use the target's model table.
Update an existing table rather than duplicating it:

```toml
[models."gpt-5.5"]
responses_lite = false
native_web_search = true
```

In the **client's** config, replace `web_search = "disabled"` with
`web_search = "cached"` or, if you explicitly want live access, `web_search = "live"`.
The proxy forwards the requested mode and options unchanged. Codex upstream
performs the search; the proxy never fetches result URLs. This is independent
of client Tool Search (`tool_search`) and Anthropic Messages WebSearch.
Search calls and public URL citations are supported; opaque search state and
requests for extra source lists are not. Upstream availability is not verified
by this setting; the tests below use a synthetic backend.

## Verify

`curl --fail http://127.0.0.1:18765/health` checks the process and local account
eligibility without inference. A successful health check does not establish
upstream access. The examples below **make inference requests** with the proxy's
account. Run them only when authorized. Run the final `codex exec` in a trusted
Git workspace.

```sh
base=http://127.0.0.1:18765/v1
curl --fail-with-body "$base/responses" -H 'Content-Type: application/json' \
  --data '{"model":"gpt-5.5","input":"Say hello in one sentence.","store":false}'
curl --no-buffer --fail-with-body "$base/responses" -H 'Content-Type: application/json' \
  --data '{"model":"gpt-5.5","input":"Say hello in one sentence.","store":false,"stream":true}'
codex exec --strict-config --ephemeral 'Reply with one short greeting; do not use tools.'
```

The first request returns a JSON response object with an `output` array. The
second returns SSE, with `response.created`, item/delta events and a terminal
`response.completed`, `response.incomplete`, or `response.failed` event once
streaming starts. A failure before SSE starts is an HTTP error with a JSON body.

### Isolated reproduction

```sh
cargo build --release --locked
unshare -Urn sh -c 'ip link set lo up && exec python3 -I scripts/check-codex-responses.py --binary target/release/llm-proxy'
```

This mock smoke uses disposable Codex home, workspace, proxy state, synthetic
credentials, and random loopback ports in a Linux network namespace. It verifies
a local fixture read, freeform patch, post-patch command and final turn; reasoning
replay, direct namespaced calls, and client tool search with deferred declarations.
It does not contact a live provider. Add `--code-mode` for the experimental custom `exec` round trip.
`--stub-only` checks the CLI against a synthetic wire stub without
the proxy. The checked-in smoke also exercises an ignored synthetic client bearer.

### Verified protocol cases

| Case | Evidence |
| --- | --- |
| Text, standard function calls, raw `apply_patch`, reasoning replay | Pinned CLI with bundled catalog through release proxy and synthetic SSE backend. Exact raw call/result content asserted; four generation requests with the default profile and four with multi-agent disabled. |
| Direct namespaces and client-side discovery | Pinned CLI's actual local stdio fixture returned structured text. Two requests for direct namespace and three for search → deferred declaration → namespaced call. Namespaced local-name collisions independently covered by Rust tests. |
| Code Mode | Opt-in pinned CLI executed a fixed local marker and returned a normal custom tool result; two mock requests. No Code Mode execution surface in the proxy. |
| Structured schema, phase, `end_turn`, interleaving, and usage | Structural request fixtures and Rust streaming/buffered parity tests. |
| Failure, bounds, and ownership | Mock pre-commit rejection and dropped SSE with one request each; Rust tests for malformed events, unfinished arguments, size limits, cancellation, credential ownership, recovery, and Anthropic regressions. |
| Opt-in hosted web search | Pinned CLI through the release proxy and synthetic upstream: cached/live tool options and public search history (two requests per mode). Rust tests verify URL citations in SSE and JSON. An opted-out route rejects search before dispatch. |
| Native compaction or native agent messages | Not implemented or live-tested. The ordinary mock workflows did not request compaction or native agent messages. |

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Connection refused or wrong route | Check `/health` on the actual port. Use `http://127.0.0.1:PORT/v1` for Codex CLI, not the Anthropic root or a complete endpoint URL. |
| Unsupported field/tool or WebSocket error | Use the bundled catalog, `web_search = "disabled"`, and `supports_websockets = false`. Submit full transcripts over HTTP. Check the unsupported features below. |
| Unknown model or capability error | Check both the client catalog and `/v1/models`. Native Responses requires a full (non-Lite) route; it rejects sampling parameters and `max_output_tokens`. |
| No usable account or auth failure | Use `llm-proxy accounts status codex` with the serving process's state directory (or via Compose). Sign in or renew the proxy account, not the client. |
| `429` | A confirmed quota error may select another account before output; a generic rate limit does not mark accounts exhausted. Check the error code, optional `Retry-After` and cached status. |
| Incomplete, interrupted or failed stream | Inspect the terminal event; EOF alone does not indicate success. The proxy does not replay committed output. If `incompatible_reasoning_state` is returned after an account/model change, start a new conversation or resend verified history without the encrypted reasoning field. |

## Field and capability matrix

| Classification | Accepted fields and policy |
| --- | --- |
| Proxy-owned | `model` is routed once; the client-facing model is the requested model. The backend request uses `stream: true` and `store: false`; the client may request buffered JSON. A client `service_tier` must match the route's configured tier (`priority` / `ultrafast`); it cannot enable a new tier. Non-Lite Codex route required. |
| Preserved | `instructions`, recognized `input` item fields, flat and namespaced `tools`, `tool_choice` (`auto`, `none`, `required`, or a matching flat named tool), `parallel_tool_calls`, supported `reasoning`, `text` including JSON schema, and bounded `prompt_cache_key`. String input/content is converted to native message parts. Text and raw custom inputs are not rewritten. |
| Validated extensions | Namespaces containing function/custom definitions; distinct `(namespace, name)` identities; deferred definitions; client `tool_search` declarations, calls and matching outputs; structured text-only tool results; assistant message phase and terminal `end_turn` when provided. Function arguments remain JSON-encoded strings. |
| Ownership-bound | Only `reasoning.encrypted_content` is supported in `include`. Its signed proxy envelope is verified against the selected account, generation, canonical model and reasoning item ID before the upstream ciphertext is restored. |
| Advisory | A bounded `client_metadata` object is accepted and stripped. Validated session/thread hints can derive upstream identity fields and fill a missing cache key, but do not authenticate the caller. |
| Opt-in hosted tool | `web_search`, public `web_search_call` history/actions and `url_citation` annotations when the non-Lite target permits [hosted web search](#hosted-web-search-optional). |
| Unsupported | Additional unrecognized fields/items, private reasoning text, media, sampling, `max_output_tokens`, arbitrary encrypted tool/agent content, compaction items/triggers, `store:true`, and stored continuation. No Responses WebSocket or `/v1/responses/compact` endpoint. |

The proxy validates stream item lifecycle, indexes, IDs, deltas and terminal
snapshots; it sends canonical Responses SSE rather than relaying raw bytes. Known
handshake/quota/transport control events are not forwarded as semantic data.
Unsupported semantic output produces a protocol error instead of being dropped.
Limits remain 32 MiB upload and re-encoded body, 30 s upload, 8 MiB upstream SSE
frame, 16 MiB retained output, 4,096 output indexes/items, 1 MiB tool input, and
12 MiB signed reasoning envelope. Native requests bypass tool-result compaction.

### Agent features and compaction

The proxy does not execute tools or manage agents. The 0.175.0 client uses
standard function/custom tool shapes for the tested discovery and Code Mode
flows. This does not imply support for every multi-agent transcript item;
`agent_message` delivery and opaque agent state remain unsupported. The pinned
client's remote compaction sends a `compaction_trigger` on ordinary
`POST /v1/responses` and expects a backend-owned encrypted compaction item.
The ordinary mock workflows did not need it. Forwarding is deferred until the
configured upstream contract and separate compaction-state ownership are verified.
Use a fresh conversation if a long session needs unsupported compaction.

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

[Architecture and provenance](../architecture.md#responses-implementation-provenance) ·
[Upstream Codex setup](../providers/codex.md) · [Verification checkpoint](../implementation-progress.md)
