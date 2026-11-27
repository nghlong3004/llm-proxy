# Current checkpoint

## State

- Quick start and common commands live in both READMEs. The configuration guide
  covers shared routing and account workflows. Provider guides own setup, limits
  and provenance for [Codex](codex.md), [Antigravity](antigravity.md) and
  [Claude Web](claude-web.md).
- The CLI supports account management by name, persistent per-provider account
  selection and Vietnamese `status` with the existing JSON schema. Unix live provider
  selection applies to new requests for the lifetime of the server process.
  [Accounts and routing](configuration.md)
- The model-mapping milestone updated the example and native `config.toml` for
  the three providers. The native update preserved other settings and mode `0600`.
  The installed binary and running services have not been updated by this work.
- Linux Docker Compose uses the host network and binds the API directly to
  `127.0.0.1:${LLM_PROXY_PORT:-18765}`. The non-root image defaults to loopback.
  The inspected reference trees ship no Dockerfile or Compose file.
  [Installation](installation.md#docker-compose) · [Pinned references](docker-reference.md)

## Verification

| Check | Result |
| --- | --- |
| Documentation audit | PASS, 15 Markdown files, 88 local links/anchors and 35 shell, TOML and JSON snippets |
| Last Rust milestone | PASS, fmt, strict Clippy, 283 tests with synthetic state and loopback upstreams including ignored tests, and a locked offline release build |
| Vietnamese CLI status | PASS, synthetic Codex and Claude Web accounts and matching JSON fields |
| Native live switching | PASS, disposable process reflected all three providers in `/health` without rewriting TOML. A long state path retained HTTP startup. |
| Release CLI and loopback | PASS, help, empty status, empty-pool routing and clean shutdown |
| Claude Web authenticated smoke | PASS, session import and buffered `claude-sonnet-4-6` text using disposable state and a random loopback port. Live streaming and images remain unverified. |

## Docker evidence

- Compose config and isolated image build: PASS on Docker Engine 29.9.3.
  Default and custom ports render with host networking and a loopback bind.
- `python3 -I scripts/check-docker.py`: PASS in disposable project
  `llm-proxy-smoke-7b067020e892`. Verified direct HTTP, non-root private state,
  persistence, hot removal and SIGINT cleanup.
- A separate random-port probe confirmed `/health` on loopback and refused a
  connection to that port on the host's non-loopback IPv4 address. The team VPN
  was not exercised. Existing services and state were untouched.
- Logs are in `/tmp/llm-proxy-docker-review-hivwzcfc`.

## Next

- Apply the Compose change with the same project and state volume when updating
  an existing deployment. Use a free loopback port. [Docker update](updating.md#docker-rebuild-and-recreate)
- Live provider streaming or upload checks require separate authorization.
