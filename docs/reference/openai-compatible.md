# Chat Completions providers

Use the [generic provider configuration](../config/openai-compatible.toml.example) as a starting point.
Merge the tables into [config.toml](configuration.md#state-directory) and restart
the proxy. Keep a private copy of the previous configuration for rollback.

## Switch without replacing configuration

The full example defines two [switchable providers](cli.md#switch-providers).
Use `llm-proxy use example` or `llm-proxy use codex` after loading it.
For Codex CLI select model `agent` to follow the active provider. For Claude Code
select `sonnet`, `opus` or `haiku`. Start a new conversation after switching.
The short example below starts with the compatible provider selected.

## Configure an instance

```toml
default_provider = "example"

[providers.example]
type = "openai_compatible"
base_url = "https://gateway.example.com/api/v1/"
api_key_env = "UPSTREAM_API_KEY"

[providers.example.models]
opus = "example-large"
sonnet = "example-large"
haiku = "example-small"

[providers.codex.models]
sonnet = "gpt-6.2-sol"
```

Choose any local instance name except the reserved codex ID. Both clients
use the [active provider's model mappings](configuration.md#model-routing).
Direct requests for example-large and example-small go to example. Direct
requests for gpt-6.2-sol still use Codex OAuth. Use manual permission prompts
until classifier support has been verified.

The proxy appends /chat/completions after removing trailing slashes. Include
the complete version and reverse-proxy prefix. Use HTTPS except on loopback.
The provider type determines the outbound API. Each request needs a model.

Set UPSTREAM_API_KEY in the **proxy process** through your secret manager.
Alternatively replace api_key_env with `api_key_file = "/run/secrets/upstream_key"`.
Use exactly one. Keys are read at startup, trimmed and limited to 8192 bytes.
A missing or invalid configured key stops startup. Restart after rotation.
Keep the listener on loopback. Local clients can spend provider quota.

For Compose merge this override with the existing proxy service. Keep the
key file outside the repository, readable by container UID 10001, mode 0600.
Set UPSTREAM_KEY_PATH to its absolute host path. Use api_key_file in the volume's
state/config.toml. Recreate the proxy container after adding a mount.

```yaml
services:
  proxy:
    secrets:
      - upstream_key
secrets:
  upstream_key:
    file: ${UPSTREAM_KEY_PATH:?Set UPSTREAM_KEY_PATH}
```

Alternatively, supply UPSTREAM_API_KEY through a private Compose override.
Place the following in a separate file outside the checkout, for example
`~/.config/llm-proxy/compose.keys.yaml`. Set UPSTREAM_API_KEY in a private
environment file next to it (mode 0600). Environment values are visible
through container inspection. Prefer a secret mount on shared hosts.

```yaml
services:
  proxy:
    environment:
      - UPSTREAM_API_KEY
```

```sh
docker compose --env-file ~/.config/llm-proxy/proxy.env \
  -f compose.yaml -f ~/.config/llm-proxy/compose.keys.yaml up -d --build
```

Keep the same Compose project name, port and volume. Use the same flags for
subsequent recreations. A restart alone does not reload environment changes.
Edit the [volume config](../installation.md#docker) with the existing editor,
then select the provider with `docker compose exec proxy llm-proxy use example`.
Replace the placeholder endpoint and model IDs with your deployment values.

## Optional capabilities

Flags in `[providers.example.options]` default to false except for streaming
usage on Messages. Set `stream_usage = false` if the gateway rejects
`stream_options`. A rejection never triggers a second inference.

| Flag | When enabled |
| --- | --- |
| single_system_message | Merge top-level instructions and all system or developer text into one leading system message |
| max_completion_tokens | Send max_completion_tokens in place of max_tokens |
| stream_usage | Request stream_options.include_usage. Defaults on for Messages and off for Responses |
| vllm_tokenize | Use the provider's vLLM Chat tokenizer for Messages preflight counts |
| reasoning_effort | Pass explicit effort through to the model |
| reasoning_content | Expose upstream reasoning_content as unsigned thinking or reasoning summaries. Enable only for client-safe content |
| parallel_tool_calls | Send the parallel flag. An explicit serial requirement otherwise fails |
| structured_output | Translate json_schema or json_object to response_format. Otherwise structured requests fail |

The proxy forwards a client-supplied output limit unchanged and omits the
token limit when absent. The upstream enforces context and generation limits.

For `POST /v1/messages/count_tokens`, enable `vllm_tokenize = true` only
when the same gateway accepts vLLM's [Chat tokenizer](https://github.com/vllm-project/vllm/blob/main/vllm/entrypoints/serve/tokenize/protocol.py).
A base URL ending in `/api/v1` sends the translated model, messages (including
images), tools, reasoning effort and response format to `/api/tokenize` on
the same origin with the provider key. No generation is requested. The proxy
uses the returned `count`. Disabled or unsupported endpoints (404, 405, 501)
use local estimation. Other failures, including malformed responses and
timeouts, remain errors. This option does not add a request to inference.

Some chat templates reject a second system message or any system message after
the first turn. Claude Code can append instructions after a user message.
For these templates add this setting to the affected provider and restart.

```toml
[providers.example.options]
single_system_message = true
```

This moves instructions from later turns to the start of the conversation.
Their text stays in order, separated by blank lines, but the model loses the
original timing. User, assistant and tool messages retain their relative order.
Leave this disabled when the upstream supports instructions in place.

### Tool screenshot history

Scaling is disabled by default. Enable it on the selected Chat provider only.
For a provider named `vllm`, the following settings show the default tiers.

```toml
[providers.vllm.options.image_history]
enabled = true
keep_original = 3
medium_count = 7
medium_scale = 0.5
old_scale = 0.25
```

Count tool images from newest to oldest across all results in the submitted
history. Keep the first three unchanged, halve each dimension of the next
seven, and scale older ones to one quarter per dimension. Fractions must
satisfy `0 < old_scale <= medium_scale <= 1`. Sizes round to the nearest pixel
with a minimum of one pixel per axis. Scaling never crops. GIF, WebP and
animated PNG occupy their positions but pass through unchanged. Direct user
images bypass scaling and do not count toward the tiers.

Each request processes static PNG and JPEG screenshots individually in memory
from the supplied originals. The proxy keeps no image cache. The optional
vLLM tokenizer receives the same transformed messages. Local fallback token
estimates retain the fixed per-image allowance. Raw `chat_translation` logs
report `tool_images_resized`. Scaling reduces detail and changes pixel
coordinates. Use an original capture for precise inspection or device actions.

A request can attempt up to 128 resizes with a combined 96 million input
pixels. Each candidate is limited to 8192 pixels per side, 8,388,608 pixels
and a decoder allocation budget of 32 MiB. Invalid images selected for
resizing or exceeded limits fail before dispatch. The original request and
the encoded Chat or tokenizer request must each fit within 32 MiB. Translation
can expand the payload, especially when escaping function arguments.

### Reasoning effort

Enable forwarding only when the upstream accepts `reasoning_effort`. Add the
following keys to the existing options table. The optional mapping below is
useful when one model rejects a level that another model accepts.

```toml
[providers.example.options]
reasoning_effort = true
effort_map."example-large" = { medium = "high" }
```

Messages reads `output_config.effort` (or top-level `reasoning_effort`).
Responses reads `reasoning.effort`. Mapping uses the exact upstream ID after
alias resolution. Only the listed levels change, once, before dispatch.
In this example a request for medium effort on example-large sends high.
Other models still receive medium. No effort is added when absent, including
for adaptive thinking alone. The accepted levels are `none`, `low`, `medium`,
`high`, `xhigh` and `max`. Check support on each upstream model. The model
catalog may describe context size without specifying supported effort levels.

Check `llm-proxy logs --provider example -v` for the actual model, outgoing
effort and usage. Effort controls generation independently of the optional
`reasoning_content` output. Keep that option off for private reasoning.
Reasoning tokens count toward the reported output total and can exhaust the
generation budget before any visible text. Check for `max_tokens` or
`response.incomplete` even when HTTP succeeded. An upstream validation error
inside SSE is terminal and does not trigger a retry at a different level.

## Compatibility

| Client | Codex route | Compatible route |
| --- | --- | --- |
| Claude Code | Full Responses translation and Codex account recovery | Messages JSON/SSE with inline images and JSON function tools |
| Codex CLI HTTP | Native Responses relay | Full-history Responses JSON/SSE with JSON function tools |
| Codex CLI WebSocket | Native session, warmups and continuations | Independent full response.create turns over upstream HTTP/SSE |

- By default, instructions and developer messages become system messages in order. Use
  inline base64 PNG, JPEG, WebP or GIF for user images. Function arguments
  must be JSON objects. An assistant turn can mix text and tool calls.
  The proxy concatenates its text blocks without adding separators and
  preserves call order and IDs in `tool_calls`. Chat cannot represent where
  each call appeared within the text. Supply all matching results before
  the next turn. Results may arrive in any order. Each tool image leaves a numbered
  marker in its tool text. After all parallel results, a user message pairs
  each marker with an inline image before any follow-up text. The model and
  template must accept images. Tool errors receive a text prefix and Claude
  tool references remain JSON text. Clients execute tools.
- Messages forwards `temperature` and `top_p` in the range 0–1, and up to four
  nonempty `stop_sequences` as `stop`. Explicit `top_k` is unsupported. Chat
  finish reason `stop` does not identify the matched stop string, so a plain
  text stop returns `end_turn` with a null stop sequence.
- Some backends send `finish_reason: "stop"` for forced function calls. In
  both JSON and SSE, the proxy treats complete `tool_calls` with this reason
  as tool use unless the response also contains a refusal. Missing IDs or
  names, duplicate IDs, invalid arguments and truncated calls still fail.
- A single-level Responses namespace can group JSON functions. Chat receives
  `group__function` names and both descriptions. The proxy restores the exact
  namespace and name for each returned call using that request's declarations.
  Resend the namespace when replaying history. Conflicting names, nested groups
  and qualified names outside 1–64 ASCII letters, digits, underscores or hyphens
  fail before dispatch. Use auto, none or required for grouped tools.
- Custom tools including raw apply_patch and Code Mode exec, deferred or strict
  functions, hosted search, compaction items and Lite extensions require native
  routing. A genuine JSON function named apply_patch remains a function.
  Disable hosted search. If the client always declares incompatible tools,
  use its native Codex route. The proxy never rewrites their operation.
- Send complete history with every turn. No previous_response_id, stored
  state, generate=false warmups, or remote compaction. Unknown top-level
  Responses options and unsupported sampling controls fail before dispatch.
  Developer priority is reduced to the system role. Item metadata, phases,
  citations, verbosity, cache controls, tier, include and reasoning replay
  are omitted. Thinking signatures and encrypted state never cross providers.
  Thinking requests alone do not turn on model reasoning.
- One choice per completion. SSE requires a finish reason and [DONE].
  Usage can follow the finish reason. The first tool streams argument fragments.
  Additional calls are buffered and emitted by index after validation. Limit
  128 calls, 8 MiB per frame, 32 MiB per encoded request and 16 MiB for
  buffered response JSON or accumulated delta memory. Truncated tools fail. Length and filtering
  produce incomplete Responses or Messages max_tokens and refusal respectively.
  Final upstream usage overrides initial estimates, including explicit zero.
  Messages reports uncached prompt tokens and cache reads separately.
  Reasoning is included in completion tokens. When usage is absent, Messages
  estimates both input and output locally, counting output UTF-8 bytes across
  fragments including tool calls. Responses keeps zero for absent usage.
  Inconsistent totals or malformed usage cause a protocol error.
- Errors after streaming starts are protocol error frames. Check the terminal
  event even on HTTP 200. There is one dispatch, no automatic fallback.
  A disconnect cancels the upstream request.

## Verify and troubleshoot

After setting the key, start `llm-proxy serve`. Health readiness checks local
configuration. Zero OAuth accounts are expected for key-only use.
These commands spend upstream quota.

```sh
curl -sS http://127.0.0.1:18765/v1/messages -H 'Content-Type: application/json' \
  -d '{"model":"sonnet","max_tokens":64,"messages":[{"role":"user","content":"Reply OK"}]}'
curl -sSN http://127.0.0.1:18765/v1/responses -H 'Content-Type: application/json' \
  -d '{"model":"example-large","input":"Reply OK","stream":true}'
```

For Claude Code use the [local settings](../inbounds/claude-code.md), run
`claude --model sonnet` and check /status. For Codex CLI install the separate
[HTTP configuration](../config/codex-chat.toml.example). This keeps native Code
Mode, WebSocket and hosted search preferences in the original home.

```sh
install -d -m 700 "$HOME/.codex-chat"
test -e "$HOME/.codex-chat/config.toml" || install -m 600 \
  docs/config/codex-chat.toml.example "$HOME/.codex-chat/config.toml"
CODEX_HOME="$HOME/.codex-chat" codex -m example-large
```

Use a direct model ID for a fixed destination or omit `-m` to use the example's
`agent` alias and follow the active provider when both define the alias.
Codex CLI 0.180.0 may warn that a custom ID lacks model metadata and use its
default client capabilities. Check the dispatched model with `llm-proxy logs -v`.
Interactive Codex can also request a JSON schema to generate a thread title.
Enable `structured_output` on the proxy only if the upstream supports that format.

Try reading one disposable text file and summarizing it in each client. Verify
the tool result and final answer. Client versions vary in the tools they send.
Use `llm-proxy logs --errors -v` for safe diagnostics. For 400 check tool types,
full history and flags. For 401/403 check the key and permissions. For 404
check the complete base path and model. For 400 or 422 with
`system_message_position`, enable `single_system_message` as described above.
Before streaming starts, HTTP `/v1/responses` translates this specific 422 to
400 so Codex CLI treats it as a request error. Logs retain the upstream 422.
Other Chat 422 responses and `/v1/messages` keep their status. The proxy uses
a fixed diagnostic for this rejection and never forwards the raw error body
or automatically retries. For 429 check upstream limits.
For stream failures verify usage options and the terminal marker.
To roll back restore the matching binary, configuration and client settings, remove
the secret mount or environment injection and restart. Account state is unchanged.

### Translation diagnostics

In raw INFO logs, join events by `request_id`. The `chat_translation` event
compares normalized input with generated Chat JSON. It counts system messages
(after inbound normalization), tools, names starting with `mcp__`, calls,
results and images. It also reports images in tool results and omitted thinking
blocks. A configured system merge is expected. `matched` means equal counts
only. `mismatch` is diagnostic and does not block dispatch. `rejected` has no
output counts. Use `upstream_attempt` to check dispatch separately.

For Messages, `chat_token_usage` compares the local estimate with the upstream
prompt token count when supplied. If `usage_reported` is false, no actual
count was received. The usage event and completed preflight log specify
`token_source` as `upstream` or `local_estimate`. Neither event records content
or tool names.
