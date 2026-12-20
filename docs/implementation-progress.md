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

## Codex quota failover

Native full requests with other input now omit signed reasoning from other
accounts after validating the model and item ID. Invalid signatures and stale
logins on the selected account still fail. Codex CLI owns reconnect and
full input recovery after `previous_response_not_found`. Messages keeps its
existing summary fallback.

## Local token estimates

Bootstrap supplies a provider-independent byte estimate for Messages. Counting
validates model recognition without requiring a provider, account or network.
Codex uses it for initial Messages input usage, missing input usage and hosted
search output. Native Responses still relies on upstream usage.

## Verification

| Check | Result |
| --- | --- |
| [Native deployment script](installation.md#publish-main-and-update-the-local-user-service) | PASS. Bash syntax and disposable Git repositories with simulated systemd and health checks. Covered staged and explicit paths, check failure, rejected push, clean retry, unstaged edits and rollback on restart or health failure. |
| Rust | PASS. Formatting and strict Clippy across all targets and features. |
| Tests and release build | PASS. 264 tests including ignored loopback contracts, locked release build. |
| Codex CLI | PASS. 0.179.0 on isolated loopback over HTTP and WebSocket, including two-account quota recovery with tool history. |
| Claude Code | PASS. With a mock upstream, Claude Code 2.1.352 displayed `/context` (36 successful counts, proxy RSS 12.53 MiB), continued chatting and denied execution on a classifier error. |
| Resource smoke | PASS. Eight workers for 15 s. RSS 11.27 MiB cold, 11.30 after one count, 21.03–54.70 sampled under load. A 31 MiB request peaked at 195.41 MiB with 164.83 after 30 s idle. |
| Messages timing | Synthetic loopback, 18 samples per size per release. Median time from client send to mock upstream headers at 1 KiB, 100 KiB and 1 MiB was 2.95, 5.75 and 32.38 ms on 2cfe8e4 and 3.31, 3.58 and 10.59 ms with local estimates. |

## Earlier checks before the local estimate change

| Check | Result |
| --- | --- |
| Native install | PASS. Rust 1.100.0 installed 0.2.1 in a temporary root without warnings. Health and model catalog verified after a config edit and restart on loopback. |
| Installation guide | PASS. Local links, shell syntax, JSON and TOML examples, Compose config. |
| Docker editor | PASS. First use and repeat edits persisted aliases across automatic restarts in a disposable Compose project using the existing local image. |
| Live Codex CLI | PASS. 0.179.0 with `gpt-6.3-astra` on HTTP and WebSocket. Two real accounts and live inference, with a pre-dispatch quota error injected on the tool result in a disposable registry. Both full requests carried signed reasoning, the call and its result. The second account returned the expected answer. |
| Direct live HTTP probes | The first account could not use `gpt-5.5`. A minimal `gpt-6.3-astra` request returned HTTP 400. The native CLI requests above succeeded. |

## Follow-up

- With authorization, check a live Codex continuation after an idle interval.
- Natural quota exhaustion was not exercised. The live test used an injected
  `usage_limit_reached` signal to avoid draining an account.
- Profile JSON allocations on large messages if peak RSS remains a concern.
