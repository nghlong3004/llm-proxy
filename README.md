# llm-proxy

A local gateway that lets coding agents use Codex subscription accounts through
either Anthropic Messages or OpenAI Responses. The proxy routes and translates
requests; the client runs tools and owns the agent loop.

[Tiếng Việt](docs/README.vi.md)

## Supported inbounds

| Client / protocol | HTTP interface | Client base URL |
| --- | --- | --- |
| [Claude Code / Anthropic Messages](docs/inbounds/claude-code.md) | `POST /v1/messages` (JSON or SSE), `POST /v1/messages/count_tokens` (local estimate) | `http://127.0.0.1:18765` |
| [Codex CLI / OpenAI Responses](docs/inbounds/codex-cli.md) | `POST /v1/responses` (JSON or SSE, full transcript); pinned CLI supports function and raw custom tools, namespaces, and client tool search | `http://127.0.0.1:18765/v1` |

Shared endpoints: `GET /health` and `GET /v1/models` (OpenAI-style list).
There is no Chat Completions, Responses WebSocket, native Responses compaction,
or stored continuation. The loopback listener has **no client authentication**;
do not expose it publicly. [Codex](docs/providers/codex.md) is the sole upstream.
Antigravity and Claude Web accounts remain manageable, not routable.

## Quick start

1. [Install natively or with Docker Compose](docs/installation.md).
2. Merge the [proxy example](docs/installation.md#configuration-examples) into
   your state directory's `config.toml` and choose a model your account can use.
   For a native run, sign in and start the server with the same state directory:

   ```sh
   llm-proxy accounts add codex --name personal --login-method device-code
   llm-proxy serve
   ```

3. Check `curl --fail http://127.0.0.1:18765/health` from another terminal.
   `status: "ok"` means the HTTP process is reachable; `ready` reflects local
   account eligibility, not live model access.
4. Configure [Claude Code](docs/inbounds/claude-code.md) or
   [Codex CLI](docs/inbounds/codex-cli.md). For Docker, use the host port shown
   in the [Compose setup](docs/installation.md#docker-compose).

## Documentation

- [Installation and state](docs/installation.md) · [Updating and rollback](docs/updating.md)
- [CLI, account commands and the optional local wrapper](docs/reference/cli.md)
- [TOML, environment variables and routing](docs/reference/configuration.md) · [Configuration examples for the proxy and clients](docs/installation.md#configuration-examples)
- [Codex sign-in, models and quota](docs/providers/codex.md) · Legacy account administration: [Antigravity](docs/antigravity.md), [Claude Web](docs/claude-web.md)
- [Architecture](docs/architecture.md) · [Development and checks](docs/conventions.md) · [Current checkpoint](docs/implementation-progress.md)
