# Codex CLI inbound (OpenAI Responses)

The proxy accepts full transcripts at `POST /v1/responses`. It returns buffered
JSON by default or HTTP server-sent events (SSE) with `stream: true`. This is a
subset of OpenAI Responses, not the Chat Completions API. It does not expose a
WebSocket, a Responses compaction endpoint, or stored continuation.

The tested client is **Codex CLI 0.175.0** with a restricted model catalog and
WebSocket disabled. Its local tools execute in the CLI, not in the proxy. The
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
regular Codex settings. This example creates the catalog under that directory;
it requires `curl` and Python 3. Change the directory or port to match your setup.

```sh
export CODEX_HOME="$HOME/.codex-llm-proxy"
install -d -m 700 "$CODEX_HOME"
curl -fsSL 'https://raw.githubusercontent.com/openai/codex/rust-v0.175.0/codex-rs/models-manager/models.json' \
  -o "$CODEX_HOME/pinned-models.json"
python3 -I - "$CODEX_HOME/pinned-models.json" "$CODEX_HOME/llm-proxy-models.json" <<'PYTHON'
import json
from pathlib import Path
import sys

catalog = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
models = [model for model in catalog["models"] if model["slug"] == "gpt-5.5"]
if len(models) != 1 or models[0].get("apply_patch_tool_type") != "freeform":
    raise SystemExit("Expected one gpt-5.5 model with native apply_patch")
models[0]["supports_search_tool"] = False
Path(sys.argv[2]).write_text(json.dumps({"models": models}) + "\n", encoding="utf-8")
PYTHON
```

Add the following to `$CODEX_HOME/config.toml`. Replace the catalog path with
its **absolute** path (for example, `printf '%s\n' "$CODEX_HOME/llm-proxy-models.json"`).
Do not duplicate existing TOML tables when merging settings.

```toml
model = "gpt-5.5"
model_provider = "llm_proxy"
model_catalog_json = "/absolute/path/to/.codex-llm-proxy/llm-proxy-models.json"
web_search = "disabled"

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

The catalog suppresses stock `tool_search`; disabling multi-agent suppresses
namespace tools. The pinned catalog's `apply_patch_tool_type = "freeform"`
selects native custom patches. The tested profile does not need `env_key`.
`/v1/models` lists recognized IDs in OpenAI format; it is **not** the Codex
capabilities catalog and should not be used as `model_catalog_url`. No discovery
GET was observed for this profile. See the [Codex settings reference](https://developers.openai.com/codex/config-reference/)
and [pinned config schema](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/config.schema.json).
Increasing client retries can start new HTTP requests, each with its own proxy budget.

## Routing

`gpt-5.5` is a recognized ID and uses the full Codex lane. A proxy alias can
select another model, but the alias must also be known to the Codex client if
used for its model selection. At startup the proxy resolves alias, registered
model or built-in ID using its configured route. The optional `llm-proxy use codex`
Unix command activates configured exact client-model mappings for new requests;
then native IDs and compatible fallback routes are considered. It does not reload
TOML. An in-flight request keeps its resolved model and provider; account
reselection is limited by the [recovery policy](#recovery-ownership-and-telemetry).
Manual `accounts use` affects new requests and invalidates old session affinity.
See [routing precedence](../reference/configuration.md#model-routing).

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
replay and tool results passed through the release proxy. It does not contact a
live provider. `--stub-only` checks the CLI against a synthetic wire stub without
the proxy. The checked-in smoke also exercises an ignored synthetic client bearer.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Connection refused or wrong route | Check `/health` on the actual port. Use `http://127.0.0.1:PORT/v1` for Codex CLI, not the Anthropic root or a complete endpoint URL. |
| Unsupported field/tool or WebSocket error | Check the pinned catalog, `multi_agent = false`, `web_search = "disabled"`, and `supports_websockets = false`. Submit full transcripts over HTTP. |
| Unknown model or capability error | Check both the client catalog and `/v1/models`. Native Responses requires a full (non-Lite) route; it rejects sampling parameters and `max_output_tokens`. |
| No usable account or auth failure | Use `llm-proxy accounts status codex` with the serving process's state directory (or via Compose). Sign in or renew the proxy account, not the client. |
| `429` | A confirmed quota error may select another account before output; a generic rate limit does not mark accounts exhausted. Check the error code, optional `Retry-After` and cached status. |
| Incomplete, interrupted or failed stream | Inspect the terminal event; EOF alone does not indicate success. The proxy does not replay committed output. If `incompatible_reasoning_state` is returned after an account/model change, start a new conversation or resend verified history without the encrypted reasoning field. |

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

[Architecture and provenance](../architecture.md#responses-implementation-provenance) ·
[Upstream Codex setup](../providers/codex.md) · [Verification checkpoint](../implementation-progress.md)
