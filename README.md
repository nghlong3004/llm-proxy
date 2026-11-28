# llm-proxy

A local Anthropic Messages gateway for coding agents. Route models to Codex,
Antigravity or Claude Web and use multiple accounts per provider. Your coding
agent still runs the tools, shell commands and agent loop.

English · [Tiếng Việt](docs/README.vi.md)

## Quick start

Install the proxy for native Ubuntu/WSL or Docker Compose. The native build uses
Rust **1.100.0**. [Installation guide](docs/installation.md)

For a native run, sign in to Codex and start the server with a model your account
can access. Complete device-code sign-in before starting the server.

```sh
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve --default-model gpt-6.1-sol
```

Open another terminal to check your accounts. The default endpoint for Claude
Code and compatible clients is `http://127.0.0.1:18765`.
[Client configuration](docs/configuration.md#client-configuration-example)

```sh
llm-proxy status
```

## Everyday commands

| Command | Use |
| --- | --- |
| `llm-proxy status` | Read cached account status, quota and reset times. |
| `llm-proxy use agy` | Switch the running proxy to another provider for new requests. |
| `llm-proxy accounts use personal` | Prefer an account within its own provider. |

See the account guide for adding, renaming and removing accounts, refreshing
usage and using quota resets. [Account commands](docs/configuration.md#accounts-and-offline-status)

## Compatibility

Clients need a configurable base URL and support for Anthropic Messages. The proxy
exposes `/v1/messages` (streaming and buffered), `/v1/messages/count_tokens` (local
estimate), `/v1/models` (configured models) and `/health` (local readiness).

| Provider | Sign-in | Main limits |
| --- | --- | --- |
| Codex (`codex`) | Browser OAuth or device code | Model access and quotas depend on the account. [Codex setup](docs/codex.md) |
| Antigravity (`agy`) | Google browser OAuth | Claude supports text, images and function tools. Gemini supports text and images. [AGY limits](docs/antigravity.md) |
| Claude Web (`claude-web`) | Claude.ai sessionKey via stdin | Text, base64 images and SSE. Client tools and structured output are unsupported. [Claude Web setup](docs/claude-web.md) |

Keep the API listener and Docker host port on loopback because the API has no
client authentication. Protect the state directory and backups, which contain
unencrypted credentials.

## Guides

- Model routing, provider switching and Claude Code setup. [Configuration](docs/configuration.md)
- Upgrade, back up state and roll back. [Updating](docs/updating.md)
- Request lifecycle, account handling and resource limits. [Architecture](docs/architecture.md)
- Run `./scripts/check-local.sh` before contributing. [Development conventions](docs/conventions.md)

Report problems with the version or revision, deployment method and a redacted
error. [Open an issue](https://github.com/nghlong3004/llm-proxy/issues)

[MIT license and third-party notices](LICENSE)
