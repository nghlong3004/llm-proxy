# Current checkpoint

[Codex CLI](inbounds/codex-cli.md) relays native Responses over HTTP/SSE or
WebSocket. Lite detection covers warmups and continuations.
[Claude Code](inbounds/claude-code.md) translates Messages to full Responses.
Both paths preserve tool output. The [examples](installation.md#configuration-examples)
use `gpt-6.3-astra` directly in Codex and via Opus in Claude Code.
Serving requires no default model. Unmapped Claude families return HTTP 400.
[Upgrade existing units and configs](installation.md#updating-and-rollback) to use explicit aliases.

## Verification

| Check | Result |
| --- | --- |
| Rust | PASS. Formatting, strict Clippy, 306 tests including ignored cases, release build |
| Configuration | PASS. Three examples parsed. Both client examples match their source files byte for byte. |
| Routing | PASS. Isolated release CLI and HTTP checks covered empty state, legacy TOML, sample aliases, versioned IDs, catalog and missing mappings. |
| Systemd | PASS. User unit verified with systemd-analyze. The installed service was not restarted. |
| Docker | PASS. Compose config, image build and isolated smoke including catalog, missing alias, state persistence and shutdown. |
| Mock Codex CLI 0.179.0 | PASS. HTTP and WebSocket, Full and Lite, tools, search and stream failures |
| Mock Claude Code 2.1.352 | PASS. Classifier 503 produced a confirmed tool denial and exit 1. No command ran. |
| Resources | PASS. Synthetic 10 s run with one worker, saturation and a near-limit request. |
| Live | Last verified before this routing change. Both clients read files and used hosted search on `gpt-6.2-sol`. |

## Follow-up

- Encrypted reasoning replay has mock coverage only. Live verification needs
  authorization and a model returning encrypted reasoning.
- Profile tokenizer and JSON allocations. Synthetic Messages RSS was 11.86 MiB
  cold, 56.88 MiB after tokenizer setup and 77.27–116.89 MiB under eight workers
  for 120 s. A 31 MiB input peaked at 222.41 MiB, with 191.79 MiB after 30 s idle.
