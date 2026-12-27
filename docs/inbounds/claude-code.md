# Claude Code

For API-key routes see [Chat Completions providers](../reference/openai-compatible.md).
The Codex OAuth setup below applies only to native Codex upstreams.

1. [Start the proxy](../installation.md) with a signed-in Codex account.
2. Merge the proxy environment and model settings from
   [settings.json.example](../config/.claude/settings.json.example) into
   `~/.claude/settings.json`. Use `http://127.0.0.1:18765` without `/v1`.
   `ANTHROPIC_AUTH_TOKEN=local` is a placeholder. Keep the listener on loopback.
3. Configure the proxy [aliases](../reference/configuration.md#model-routing).
   The example routes Opus to `gpt-6.3-astra`. Start `claude --model opus`
   and use `/status` to check the gateway.

The sample disables non-streaming fallback after an interrupted stream.
[Claude Code settings](https://code.claude.com/docs/en/settings) ·
[Environment variables](https://code.claude.com/docs/en/env-vars)

## Messages translation

`POST /v1/messages` translates Anthropic Messages to full Codex Responses
with top-level `tools`. Results return as Messages JSON or SSE.
Claude Code manages permissions, local tools and the conversation.

| Input | Handling |
| --- | --- |
| Text and images | Text and inline base64 PNG, JPEG, WebP or GIF |
| Tools | `tool_use` and `tool_result` become matching function calls and outputs. Full results pass through. `disable_parallel_tool_use` controls parallel calls. |
| Tool discovery | A `tool_reference` inside a result becomes JSON text with its type and name. A top-level reference returns 400. |
| WebSearch | Codex runs hosted search with supported domain filters. `max_uses` is unenforced. |
| Output | JSON schema and reasoning summaries are supported. A positive `max_tokens` does not cap Codex output. |

The native Codex route does not implement Anthropic sampling controls.
[Chat routes](../reference/openai-compatible.md#optional-capabilities) translate
temperature, top_p and stop sequences. Documents, remote images and hosted
code execution are unsupported.

`POST /v1/messages/count_tokens` uses a local estimate by default. Chat providers
can opt into [vLLM tokenization](../reference/openai-compatible.md#optional-capabilities).
The local estimator counts roughly one token per four UTF-8 bytes of text and adds
allowances for messages, images and tools. It needs no account or upstream call.
The same estimate supplies initial stream usage and fills in missing input usage.
Reported upstream usage takes precedence at completion. The breakdown in
`/context` can differ from actual usage, especially for code and multilingual text.

## Action review

For clients that support a separate classifier, run
`CLAUDE_CODE_AUTO_MODE_SERVER=0 claude --model sonnet --permission-mode auto`.
The proxy routes recognized reviews via [auto_review](../reference/configuration.md#action-review).
Use `llm-proxy use --classifier codex` to switch reviews independently of chat.
Errors never grant approval. Use regular permission prompts if review is unavailable.

## Verify

This request uses account quota.

```sh
curl --fail-with-body -N http://127.0.0.1:18765/v1/messages \
  -H 'Content-Type: application/json' \
  --data '{"model":"sonnet","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"Reply with OK."}]}'
```

A completed stream ends with `message_stop`. For errors or early EOF, look up
`x-request-id` in the [request logs](../reference/configuration.md#reading-request-logs).
