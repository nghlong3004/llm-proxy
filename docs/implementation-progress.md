# Current checkpoint

[Codex CLI](inbounds/codex-cli.md) relays native Responses over HTTP/SSE or
WebSocket. Lite detection covers warmups and continuations.
[Claude Code](inbounds/claude-code.md) translates Messages to full Responses.
Both paths preserve tool output. The [proxy example](installation.md#configuration-examples)
routes Opus and Fable to `gpt-6.3-astra`. [Config updates](installation.md#editing-a-running-proxy)
cover foreground, systemd and Compose.

## Verification

| Check | Result |
| --- | --- |
| Rust | PASS. Formatting, strict Clippy, 306 tests including ignored cases, release build |
| Configuration | PASS. Three examples parsed. Systemd restarted with the sample and reported ready. Mock routing verified all four aliases and versioned Claude IDs. |
| Docker | PASS. Image build, isolated Compose smoke, first config, alias reload and protection against conflicting edits. |
| Mock Codex CLI 0.179.0 | PASS. HTTP and WebSocket, Full and Lite, tools, search and stream failures |
| Mock Claude Code 2.1.352 | PASS. Classifier 503 produced a confirmed tool denial and exit 1. No command ran. |
| Live | PASS. Both clients read files and used hosted search on `gpt-6.2-sol`. Codex file read used WebSocket. Codex search used HTTP with the `gpt-5.5` CLI profile. |

## Follow-up

- Encrypted reasoning replay has mock coverage only. Live verification needs
  authorization and a model returning encrypted reasoning.
- Profile tokenizer and JSON allocations. Synthetic Messages RSS was 11.86 MiB
  cold, 56.88 MiB after tokenizer setup and 77.27–116.89 MiB under eight workers
  for 120 s. A 31 MiB input peaked at 222.41 MiB, with 191.79 MiB after 30 s idle.
