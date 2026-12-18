# Claude Code

1. [Start the proxy](../installation.md) with a signed-in Codex account.
2. Merge [settings.json.example](../config/.claude/settings.json.example) into
   `~/.claude/settings.json`. Use `http://127.0.0.1:18765` without `/v1`.
   `ANTHROPIC_AUTH_TOKEN=local` is a placeholder. Keep the listener on loopback.
3. Start `claude --model sonnet`. Use `/status` to check the gateway.
   The sample [alias](../reference/configuration.md#model-routing) routes Sonnet to `gpt-6.2-sol`.

The sample sets medium effort, enables MCP tool discovery and disables
non-streaming fallback after an interrupted stream.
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

Documents, remote images, Anthropic sampling controls and hosted code execution
are unsupported. `POST /v1/messages/count_tokens` returns a local estimate.

## Action review

For clients that support a separate classifier, run
`CLAUDE_CODE_AUTO_MODE_SERVER=0 claude --model sonnet --permission-mode auto`.
The proxy routes recognized reviews via [auto_review](../reference/configuration.md#action-review).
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
