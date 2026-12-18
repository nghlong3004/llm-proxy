# Current checkpoint

Version 0.2.1 locks pin-project-lite 0.2.19 and the serde crates at 1.0.230.
The [installation guide](installation.md#updating-and-rollback) covers editing
the active config on native systems and in the Compose volume.

The application resolves aliases, model policies and review overrides. Codex
owns endpoint defaults, direct GPT ID recognition, tier suffixes and search model
selection. The [nested provider settings](reference/configuration.md#codex-endpoints)
are optional; legacy flat endpoint keys still load. The catalog lists configured
models and aliases only, not every directly usable GPT ID.

HTTP inbounds are grouped by protocol family: `anthropic/` owns Messages and
counting, `openai/` owns Responses and its client WebSocket. The shared HTTP
listener requires both adapters. Persistence and bounded HTTP/SSE framing are
outbound adapters. Codex owns OAuth, translation and native relay. [Login](reference/cli.md#add-or-renew)
is Codex-only. Startup checks configured providers against the provider registry.

[Codex CLI](inbounds/codex-cli.md) relays native Responses over HTTP/SSE or
WebSocket. Native requests preserve explicit `service_tier` values. Idle upstream
sockets answer Pings and use a 30 s heartbeat with a 5 s Pong timeout. A lost
socket requires full input to reconnect. Dispatched requests are never replayed
after a transport failure.
[Claude Code](inbounds/claude-code.md) translates Messages to full Responses.
Both paths preserve tool output. The [examples](installation.md#configuration-examples)
use `gpt-6.3-astra` directly in Codex and via Opus in Claude Code.
Serving requires no default model. Unmapped Claude families return HTTP 400.

## Verification

| Check | Result |
| --- | --- |
| Rust | PASS. Formatting and strict Clippy across all targets and features. |
| Tests and release build | PASS. 260 tests including ignored loopback contracts, locked release build. |
| Native install | PASS. Rust 1.100.0 installed 0.2.1 in a temporary root without warnings. Health and model catalog verified after a config edit and restart on loopback. |
| Installation guide | PASS. Local links, shell syntax, JSON and TOML examples, Compose config. |
| Docker editor | PASS. First use and repeat edits persisted aliases across automatic restarts in a disposable Compose project using the existing local image. |
| Live checks | Not run. No existing service or account state changed. |

## Follow-up

- With authorization, check a live Codex continuation after an idle interval.
- Encrypted reasoning replay has mock coverage only. Live verification needs
  authorization and a model returning encrypted reasoning.
- Profile tokenizer and JSON allocations. Synthetic Messages RSS was 11.86 MiB
  cold, 56.88 MiB after tokenizer setup and 77.27–116.89 MiB under eight workers
  for 120 s. A 31 MiB input peaked at 222.41 MiB, with 191.79 MiB after 30 s idle.
