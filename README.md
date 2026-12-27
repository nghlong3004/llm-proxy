# llm-proxy

[Tiếng Việt](docs/README.vi.md)

Use Claude Code or Codex CLI with a Codex subscription or an
[OpenAI-compatible Chat Completions service](docs/reference/openai-compatible.md).
The proxy routes by model. Each client runs its own tools and sends full results.

| Client | Base URL | Protocol |
| --- | --- | --- |
| [Claude Code](docs/inbounds/claude-code.md) | `http://127.0.0.1:18765` | Messages over HTTP/SSE |
| [Codex CLI](docs/inbounds/codex-cli.md) | `http://127.0.0.1:18765/v1` | Responses over HTTP/SSE or WebSocket |

**Keep the listener on loopback.** Anyone who can reach it can use your accounts.

## Quick start with Codex OAuth

[Install the proxy](docs/installation.md) and copy the connection and model settings
you need from the [examples](docs/installation.md#configuration-examples).
Choose a model your account supports. For a native installation, run

```sh
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve
```

Check `curl --fail http://127.0.0.1:18765/health` in another terminal.
`ready` reports local account eligibility. Start your client to verify inference.

[Follow requests](docs/reference/cli.md#request-logs) with `llm-proxy logs -f`
or `docker compose exec proxy llm-proxy logs -f`. Use `--errors -v` to inspect failures.

[Edit config and restart](docs/installation.md#editing-a-running-proxy) ·
[Configuration and logs](docs/reference/configuration.md) · [Account commands](docs/reference/cli.md) ·
[Architecture](docs/architecture.md) · [Checks](docs/conventions.md) · [Checkpoint](docs/implementation-progress.md)
