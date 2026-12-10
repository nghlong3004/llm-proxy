# Claude Code over Anthropic Messages

[Installation](../installation.md) · [CLI reference](../reference/cli.md) ·
[Proxy configuration](../reference/configuration.md) · [Codex provider](../providers/codex.md)

Claude Code sends Anthropic Messages requests to the proxy; inference runs on
Codex, not on a Claude model. The proxy uses its own Codex account and translates
requests and responses. Claude Code owns the conversation, permission decisions,
filesystem access, shell commands, MCP clients, and the tool loop. The proxy
never executes client tools.

Keep the listener on **loopback**. It has **no client authentication**: any
process that can reach it can use your proxy accounts. Do not publish or tunnel
the port to untrusted clients. The client credential below is a placeholder, not
a security control, and is not forwarded to Codex.

## Set up the proxy and client

1. [Install the proxy](../installation.md) and sign in to a Codex account. On a
   native installation, for example:

   ```sh
   llm-proxy accounts add codex --name personal --login-method device-code
   ```

   This contacts the provider and stores OAuth credentials. Use the **same state
   directory** for sign-in and serving. With Compose, sign in inside the `proxy`
   container and use its persistent state, not your native state directory.

2. Create or merge the following into `<state-dir>/config.toml`. Do not replace
   unrelated settings. Use a `default_model` your account can access; repository
   examples are not entitlement checks.

   ```toml
   default_model = "gpt-5.5"
   ```

   Run `llm-proxy serve` in a terminal for a native run. Restart after TOML
   changes. If you use the supplied systemd unit or Compose, its launch flags can
   override the model and port; see the [installation guide](../installation.md).

3. Merge these keys into the Claude Code user settings file,
   `~/.claude/settings.json`. The variables belong to the **Claude Code process**,
   not to the proxy or its container.

   ```json
   {
     "model": "sonnet",
     "env": {
       "ANTHROPIC_BASE_URL": "http://127.0.0.1:18765",
       "ANTHROPIC_AUTH_TOKEN": "local"
     }
   }
   ```

   Use the **root URL** with your host port, **no `/v1`**. Claude Code appends
   `/v1/messages` itself. Use the placeholder rather than an Anthropic or Codex
   secret. Start a new `claude` session in your workspace. Alternatively, set
   the two variables in the shell and start `claude --model sonnet`. See the
   official [gateway connection guide](https://code.claude.com/docs/en/llm-gateway-connect.md)
   and [model settings](https://code.claude.com/docs/en/model-config.md).

## Smoke checks

The following two reads need no provider request. `ready` reports local
account eligibility, not successful inference. The models endpoint is a local
catalog, not an upstream inventory.

```sh
proxy=http://127.0.0.1:18765
curl --noproxy '*' --fail-with-body -sS "$proxy/health"
curl --noproxy '*' --fail-with-body -sS "$proxy/v1/models"
```

Token counting uses the Messages parser and a local estimator; it needs no
provider credentials and does not test whether a model or its generation
features work upstream. The JSON response is `{"input_tokens": ...}`. This is
not an Anthropic tokenizer result or a billing count; enabled tool-result
compaction can change the estimate.

```sh
curl --noproxy '*' --fail-with-body -sS "$proxy/v1/messages/count_tokens" \
  -H 'Content-Type: application/json' \
  --data '{"model":"sonnet","messages":[{"role":"user","content":"Reply with OK."}]}'
```

**The next two requests use your signed-in Codex account and may consume
quota.** They do not need an auth header or `anthropic-version` at this listener.

```sh
# Buffered: one JSON message with content, stop reason, and usage.
curl --noproxy '*' --fail-with-body -sS "$proxy/v1/messages" \
  -H 'Content-Type: application/json' \
  --data '{"model":"sonnet","max_tokens":64,"messages":[{"role":"user","content":"Reply with OK."}]}'

# SSE: show headers and flush events as they arrive.
curl --noproxy '*' --fail-with-body -sS -i -N "$proxy/v1/messages" \
  -H 'Content-Type: application/json' \
  --data '{"model":"sonnet","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

For SSE, expect `Content-Type: text/event-stream`, `message_start`, content
block events and `message_stop` on completion. `ping` can arrive before model
output. An `error` event or EOF without `message_stop` is not success, even if
HTTP started with 200. Closing the stream cancels inference.

## Routing

- **At startup:** registered IDs and aliases take precedence. Generic `sonnet`,
  `opus`, `haiku`, `fable`, and versioned `claude-<family>-…` labels without a
  startup alias or model registration use `default_model`. Unknown names are
  rejected. `[1m]` is recognized as a client suffix, not an upstream context
  upgrade. The response still reports the requested client model ID.
- **Optional mappings:** add exact IDs or family keys under
  `[model_mappings.claude_code]` and restart to load the file. For example:

  ```toml
  [model_mappings.claude_code]
  sonnet = { codex = "gpt-6.2-sol" }
  ```

  Run `llm-proxy use codex` (or `docker compose exec proxy llm-proxy use codex`)
  against the running server's state directory to activate them. Merely setting
  `default_provider = "codex"` does not activate the mappings. An exact mapping
  wins; then a model recognized directly on Codex, a Claude family mapping, or a
  compatible startup route can be used. The live selection affects new inference
  requests only. In-flight requests retain their route, including on account
  failover, and restart clears the live selection. This command is distinct from
  `llm-proxy accounts use NAME`, which prefers a Codex account.

Account failover is limited to confirmed quota exhaustion and eligible
pre-output credential or account changes. Generic 429, permissions, model
errors, 5xx and ambiguous transport failures do not trigger account rotation.
The proxy does not replay after model output or an uncertain dispatch.

## Compatibility and limits

| Area | What this proxy implements |
| --- | --- |
| Messages | Buffered JSON or SSE, text, and text system instructions, including `system` messages in history. `GET /v1/models` is a proxy catalog; there is no Anthropic API pass-through, Files API, Batches API, or managed-agent service. |
| Images | Inline base64 PNG, JPEG, WebP and GIF input. Image URLs, file references, documents and audio blocks are not supported. |
| Client tools | JSON-schema function declarations and `tool_use` / `tool_result` translation. Claude Code executes calls. Tool results can contain text or supported inline images. The Codex Lite lane disables parallel calls; the full lane can support them. Anthropic strict and deferred tool behavior is not reproduced. |
| Hosted tools | `web_search_*` is bridged to Codex search, using the search model and domain filters where provided. This is not Anthropic search and does not enforce `max_uses`. Other hosted tools such as web fetch, code execution and hosted tool search are not supported. |
| Reasoning and output | Codex effort comes from `output_config.effort` or `reasoning_effort` (default `medium`). The proxy returns reasoning summaries when available; encrypted state replays only for a verified account, login generation and model. JSON-schema output is translated to Codex structured output; other output formats are not supported. |
| Request options | A supplied `max_tokens` must be a positive integer, but it is **not enforced** as a Codex output cap. Anthropic thinking budgets, sampling, stop sequences, cache hints and other beta fields are not passed through. Recognized Claude Code summarization requests can use lower effort; Anthropic server-side compaction is not implemented. |

Tool-result compaction, if enabled, is a separate filter for recognized client
results, not server-side conversation compaction or tool execution. See the
[configuration reference](../reference/configuration.md) for its scope and the
[Codex provider guide](../providers/codex.md) for execution options.

## Action review and Auto mode

Use the default permission mode for initial setup. The proxy does not forward
Anthropic server-side `safeguards` or return `safeguard_results`. If your Claude
Code version and configuration support **separate client-side classifier
requests**, start a new session with your gateway configuration in place:

```sh
CLAUDE_CODE_AUTO_MODE_SERVER=0 claude --model sonnet --permission-mode auto
```

This temporary [Claude Code setting](https://code.claude.com/docs/en/env-vars.md)
stops asking for server-side review; it does not disable permissions or guarantee
that a given client will issue a separate classifier request. The proxy recognizes
a non-streaming request with absent or empty tools and the expected system prompt
prefix. It routes that request without the conversation's cache/session identity
or encrypted reasoning replay. The prefix is a routing hint, not authentication.

Startup routing uses `[auto_review]` (model defaults to `gpt-6-luna`; choose a
model your account can access). After `llm-proxy use codex`, the live mapping
resolves the requested model **instead of** the `[auto_review]` override, even for
recognized reviews. Restart without reactivating mappings to use the separate
startup review route. Review errors remain errors; the proxy never manufactures
an approval. Use normal permission prompts if Auto mode is unavailable or cannot
check actions in your session.

### Recorded checks

- **Claude Code 2.1.322:** historical local mock checks passed for a text request
  with effort translation and, separately, for explicit action-review routing
  and a deliberate classifier failure that blocked the synthetic command.
- **Claude Code 2.1.340:** the isolated classifier check reached the separate
  mock route and the synthetic command did not run. The check reported
  **BLOCKED** (exit 2) because the client exited nonzero, so the full harness
  pass criteria were not met.
- Neither check used a real account or verifies live entitlement, broad client
  compatibility, or the safety of a Codex model as a classifier.

To reproduce the classifier check on Linux, from the repository root with a
built release proxy and installed `claude`:

```sh
unshare -Urn sh -c 'ip link set lo up && exec python3 -I scripts/check-auto-review.py'
```

The script uses disposable homes and state, synthetic credentials, and a local
upstream that deliberately fails classifier requests. Exit 2 means blocked or
inconclusive, not approval.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| Connection refused or wrong server | Check `/health` from the same environment as Claude Code. Verify the configured port and loopback visibility for the native, WSL, or Compose deployment. |
| 404 or Claude Code asks for login | Use the root URL and set `ANTHROPIC_AUTH_TOKEN=local` in the shell or user settings; a project settings file may be loaded too late on first run. In a session, `/status` shows the active gateway and credential source. Check for inherited provider or credential overrides. |
| Wrong or missing model | Check the client model, active mapping and launch flags. `/v1/models` does not verify access, and Claude Code's optional gateway discovery filters out IDs such as `gpt-…`. Use the configured model or Claude-family alias instead of relying on discovery. |
| Unsupported hosted tool or block | Remove the unsupported feature or use supported input. If MCP tool search is the issue, Claude Code's `ENABLE_TOOL_SEARCH=false` loads tool definitions upfront. It does not turn local MCP execution into a proxy feature. |
| 401, 403, 429 or no usable account | Check `llm-proxy accounts status codex` on the same state directory for cached account status. The placeholder token will not fix Codex authentication, model permission, or quota. |
| Interrupted stream or repeated tool work | Check `error` events and `x-request-id` for correlation with the proxy's metadata logs. `CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK=1` disables Claude Code's separate fallback when a stream breaks, not the proxy's buffered endpoint. `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` reduces unrelated client traffic, but is not network isolation. |
