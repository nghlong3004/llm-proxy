# Codex CLI inbound (OpenAI Responses)

The proxy accepts full transcripts at `POST /v1/responses`. It returns buffered
JSON by default or HTTP server-sent events (SSE) with `stream: true`. This is a
subset of OpenAI Responses, not the Chat Completions API. It does not expose a
WebSocket, a Responses compaction endpoint, or stored continuation.

The smoke supports **Codex CLI 0.175.0 and 0.178.0** with their bundled `gpt-5.5`
and `gpt-6.2-sol` profiles over HTTP, against a synthetic upstream. The latter tests
Code Mode and its `additional_tools` prefix, not live model availability. Local
tools execute in the CLI. The listener is unauthenticated and loopback-only by
default; the proxy owns the upstream Codex OAuth credentials.

## Set up the proxy

Follow [installation](../installation.md) and sign in to a [Codex
subscription account](../reference/cli.md#add-or-renew) in the same state directory
that the server will use. Merge the
[proxy example](../config/.local/state/llm-proxy/config.toml.example) into
`<state-dir>/config.toml`, keeping existing settings. Choose a model your account
can access. The example uses full Responses. Run `llm-proxy serve` with the same state
and restart after config changes. The server's `default_model` does not replace
an explicit model sent by Codex CLI.

## Configure Codex CLI

Merge the [Codex CLI example](../config/.codex/config.toml.example) into
`~/.codex/config.toml` (or `$CODEX_HOME/config.toml`). Do not duplicate tables.
Adjust the loopback port to match your proxy. The base URL ends in **`/v1`**,
not `/responses`; no client API key or `env_key` is needed. Set
`web_search = "disabled"` if you want to test without hosted search first.

The tested `gpt-5.5` profile uses native freeform `apply_patch` and client-side
Tool Search without a custom catalog or multi-agent override. Model selection
can change the client's tool profile. `/v1/models` is an OpenAI-style local
catalog, not a Codex `model_catalog_url`. Increasing client retries can start
new requests with separate proxy budgets. See the [Codex settings reference](https://developers.openai.com/codex/config-reference/)
and [pinned config schema](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/config.schema.json).

## Routing

Select an account-supported model in Codex CLI, either with `/model` or the
client's `model` setting. The CLI sends its selected model ID even if you omit
`model` from its config. The proxy routes recognized IDs to the same upstream
ID by default; no alias or identity mapping is needed. The
[proxy example](../config/.local/state/llm-proxy/config.toml.example) shows
optional explicit 1:1 mappings.

Choose the upstream format on the **resolved target** under `[models."MODEL_ID"]`:

- `responses_lite = false` (the example): full Responses accepts ordinary text
  and top-level `tools`. With the tested `gpt-6.2-sol` profile it lifts one
  leading developer `additional_tools` catalog into `tools` unchanged.
- `responses_lite = true`: native Lite requires `additional_tools` and keeps
  validated batches in their original positions. Use this for a compatible
  profile that sends declarations during the conversation. The plain `curl`
  examples below need full Responses.

Both preserve namespaces, custom grammar and `reasoning.context`. Neither
accepts mixed top-level and in-band catalogs or duplicate tools. If unset,
[model policy](../reference/configuration.md#model-routing) selects the format;
client headers do not override it. This setting also affects Messages requests
routed to the same model.

If you intentionally want to change an ID, use `[aliases]` in startup routing
or an exact `[model_mappings.<group>]` entry after `llm-proxy use codex` (use the
same state directory as the server). The group name is organizational, not an
inbound filter. Mapping an ID does not change the client's capabilities catalog.
The `use` command does not reload TOML. An in-flight request keeps its route;
account reselection is subject to the [recovery policy](#recovery-ownership-and-telemetry).
Manual `accounts use` affects new requests and invalidates old session affinity.
See [routing precedence](../reference/configuration.md#model-routing).

## Hosted web search (optional)

Only opt in if your upstream model and account support the hosted `web_search`
tool. The example files pair `web_search = "live"` in the **client** with
`native_web_search = true` on the resolved `gpt-6.2-sol` route in the **proxy**.
If you use another target, set `native_web_search = true` in its model
table instead. Restart the proxy after edits. In the client, choose `"cached"`
to request cached search, `"live"` for live access, or `"disabled"` to omit the
hosted tool.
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
  --data '{"model":"gpt-6.2-sol","input":"Say hello in one sentence.","store":false}'
curl --no-buffer --fail-with-body "$base/responses" -H 'Content-Type: application/json' \
  --data '{"model":"gpt-6.2-sol","input":"Say hello in one sentence.","store":false,"stream":true}'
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
replay, direct namespaced calls, client tool search with deferred declarations,
and the direct `gpt-6.2-sol` Code Mode round trip. It does not contact a live
provider. Add `--code-mode` to also test opt-in Code Mode on `gpt-5.5`.
Add `--lite` to exercise the GPT-6 Lite route instead of full Responses.
`--stub-only` checks the CLI against a synthetic wire stub without
the proxy. The checked-in smoke also exercises an ignored synthetic client bearer.

### Authorized live reproduction

Only run this after authorizing real inference and quota use:

```sh
cargo build --release --locked --example codex-live-gateway
python3 -I scripts/check-codex-live.py --allow-live \
  --state-dir "$HOME/.local/state/llm-proxy" --model MODEL_ID
```

The helper starts a separate random loopback listener using the existing account
store. It does not restart the service, copy credentials, or save routing changes;
normal credential refresh and quota bookkeeping still persist. CLI files, MCP
fixture and edited files are disposable. It tests JSON/SSE, repeated namespace
groups, tool loops, discovery, Code Mode, search and optional encrypted replay.
`--client-config PATH` copies boolean feature flags only. `--client-model ID`
selects a different CLI catalog profile mapped to `--model` in this test host.
`--lane lite` selects a test-only Lite route. Exit 2 means blocked: unavailable
models, missing upstream reasoning, or exhausted quota are not passing tests.
After quota exhaustion, remaining cases are skipped without more inference.

Live full-lane verification on CLI 0.178.0 covered text, repeated namespaces,
shell/patch, MCP invocation, deferred discovery, Code Mode and hosted search.
Conventional function/custom tools and hosted search used the `gpt-5.5` client
catalog routed to the available GPT-6 model. The direct GPT-6 Code Mode profile
completed tool/MCP loops but did not emit hosted-search items. Upstream returned
no encrypted reasoning for the replay probe; live encrypted replay remains
unverified. A later run exhausted quota, so live Lite was not executed. Synthetic
Full/Lite replay and failure tests remain separate evidence.

### Verified protocol cases

| Case | Evidence |
| --- | --- |
| Text, standard function calls, raw `apply_patch`, reasoning replay | Pinned CLI with bundled catalog through release proxy and synthetic SSE backend. Exact raw call/result content asserted; four generation requests with the default profile and four with multi-agent disabled. |
| Direct namespaces and client-side discovery | Pinned CLI's actual local stdio fixture returned structured text. Two requests for direct namespace and three for search → deferred declaration → namespaced call. Namespaced local-name collisions independently covered by Rust tests. |
| Code Mode | Direct `gpt-6.2-sol` profile and opt-in `gpt-5.5`: CLI executed a fixed local marker and returned its custom result (two requests per profile). CLI 0.178.0 passed both full and Lite GPT-6 routes, including changing reasoning ciphertext and checking replay on the next turn. No execution surface in the proxy. |
| Structured schema, phase, `end_turn`, interleaving, and usage | Structural request fixtures and Rust streaming/buffered parity tests. |
| Failure, bounds, and ownership | Mock pre-commit rejection and dropped SSE with one request each; Rust tests for malformed events, unfinished arguments, size limits, cancellation, credential ownership, recovery, and Anthropic regressions. |
| Opt-in hosted web search | Pinned CLI through the release proxy and synthetic upstream: cached/live tool options and public search history (two requests per mode). Rust tests verify URL citations in SSE and JSON. An opted-out route rejects search before dispatch. |
| Native compaction or native agent messages | Not implemented or live-tested. The ordinary mock workflows did not request compaction or native agent messages. |

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Connection refused or wrong route | Check `/health` on the actual port. Use `http://127.0.0.1:PORT/v1` for Codex CLI, not the Anthropic root or a complete endpoint URL. |
| Unsupported field/tool or WebSocket error | Use the bundled catalog, `web_search = "disabled"`, and `supports_websockets = false`. Submit full transcripts over HTTP. Check the unsupported features below. |
| Unknown model or capability error | Check both the client catalog and `/v1/models`. Check the [tool format](#routing) against the configured route. Sampling parameters and `max_output_tokens` are unsupported. |
| No usable account or auth failure | Use `llm-proxy accounts status codex` with the serving process's state directory (or via Compose). Sign in or renew the proxy account, not the client. |
| `429` | A confirmed quota error may select another account before output; a generic rate limit does not mark accounts exhausted. Check the error code, optional `Retry-After` and cached status. |
| Incomplete, interrupted or failed stream | Inspect the terminal event; EOF alone does not indicate success. The proxy does not replay committed output. If `incompatible_reasoning_state` is returned after an account/model change, start a new conversation or resend verified history without the encrypted reasoning field. |

## Field and capability matrix

| Classification | Accepted fields and policy |
| --- | --- |
| Proxy-owned | `model` is routed once; the client-facing model is the requested model. The backend request uses `stream: true` and `store: false`; the client may request buffered JSON. A client `service_tier` must match the route's configured tier (`priority` / `ultrafast`); it cannot enable a new tier. |
| Preserved | `instructions`, recognized `input` item fields, flat and namespaced `tools`, `tool_choice` (`auto`, `none`, `required`, or a matching flat named tool), `parallel_tool_calls`, supported `reasoning`, `text` including JSON schema, and bounded `prompt_cache_key`. String input/content is converted to native message parts. Text and raw custom inputs are not rewritten. |
| Validated extensions | Namespace groups may repeat with disjoint function/custom declarations; duplicate `(namespace, name)` tools are rejected. Deferred definitions, client `tool_search` declarations/calls/matching outputs, structured text-only tool results, assistant message phase and terminal `end_turn` are preserved. Function arguments remain JSON-encoded strings. |
| Ownership-bound | Only `reasoning.encrypted_content` is supported in `include`. Its signed proxy envelope is verified against the selected account, generation, canonical model and reasoning item ID before the upstream ciphertext is restored. |
| Advisory | A bounded `client_metadata` object is accepted and stripped. Validated session/thread hints can derive upstream identity fields and fill a missing cache key, but do not authenticate the caller. |
| Opt-in hosted tool | `web_search`, public `web_search_call` history/actions and `url_citation` annotations when the target permits [hosted web search](#hosted-web-search-optional). |
| Unsupported | Additional unrecognized fields/items, private reasoning text, media, sampling, `max_output_tokens`, arbitrary encrypted tool/agent content, compaction items/triggers, `store:true`, and stored continuation. No Responses WebSocket or `/v1/responses/compact` endpoint. |

The proxy validates stream item lifecycle, indexes, IDs, deltas and terminal
snapshots. It relays supported native deltas, parts and search progress without
converting them to Messages blocks. The proxy filters private fields, numbers
public frames and supplies missing final items from validated snapshots. Buffered
JSON uses the same terminal response as SSE. Quota and transport controls stay
internal.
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

The proxy uses the shared [recovery budgets and retry rules](../reference/configuration.md#recovery).
It waits for semantic output before sending SSE headers: failures before then
are HTTP JSON errors; failures after commitment end with `response.failed`.
Handshake and quota frames do not commit a request. EOF is not success.

For affinity, the first valid header wins: `thread-id`, `thread_id`, `session-id`,
then `session_id`. IDs are 1–256 ASCII identifier characters. A distinct thread
ID does not inherit affinity; window IDs, turn metadata and cache keys do not
merge sessions. The process retains up to 1,024 bindings with a 30-minute sliding
expiry. Manual account changes invalidate old affinity.

Encrypted reasoning is checked independently of affinity against the selected
account, generation, canonical model and reasoning item ID. The proxy signs the
reasoning item once, at its first completion. A later response snapshot may
repeat the same item with different ciphertext, but cannot replace the signed
value. Changes to the item ID or completed summary remain protocol errors.
A matching envelope can survive restart because its signing key persists
privately. An identity mismatch requires resending without encrypted reasoning
or starting a fresh conversation.

Request and attempt logs contain timing, route, outcome and terminal usage, not
prompts, tool payloads, credentials or reasoning envelopes. See
[architecture](../architecture.md#controlled-native-responses-path) for the wire
and telemetry boundaries.

[Architecture and provenance](../architecture.md#responses-implementation-provenance) ·
[Upstream Codex setup](../reference/cli.md#accounts) · [Verification checkpoint](../implementation-progress.md)
