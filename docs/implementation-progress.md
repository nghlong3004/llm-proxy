# Current checkpoint

## State

- Documentation starts with separate [Claude Code](inbounds/claude-code.md) and
  [Codex CLI](inbounds/codex-cli.md) guides. The [Codex upstream guide](providers/codex.md)
  owns sign-in and quota; the [CLI](reference/cli.md) and
  [configuration](reference/configuration.md) references cover flags, TOML and
  environment ownership. This reorganization did not change runtime behavior.
- `POST /v1/responses` serves buffered JSON and HTTP SSE through the same
  application and admission pool as Anthropic Messages. Native Codex translation
  preserves ordered function and raw custom-tool calls/results, including local
  `apply_patch`; the proxy executes no client tools. Native transcripts bypass
  the existing tool-result compactor. [Fields and client profile](inbounds/codex-cli.md)
- Codex is the sole outbound inference backend. Retired Antigravity and Claude
  Web inference adapters are removed; legacy account administration, credential
  records, and sign-in/import remain available. No installed binary, state
  directory or running service was changed.
- The shared recovery policy counts selections separately from inference sends,
  including the definite-401 resend, and applies an independent pre-output
  deadline. Only the established quota/auth/account-change classifications permit
  reselection. Native Responses primes SSE without exposing handshake events;
  incomplete and failed outcomes remain distinct. [Recovery](inbounds/codex-cli.md#recovery-ownership-and-telemetry)
- Explicit Responses session/thread identity supports bounded local affinity with
  eligibility, generation and manual-selection checks. Signed reasoning replay
  independently verifies login generation, item and model. Logs are metadata-only.
- Starting checkout `fbfba2ccbfa7d6c7c7113c04e84564d5f1f1495e`; reference
  `vayungodara/cliproxy-rs@5c64274a6fb47544316c5e43bd4a70ff49296e06` inspected
  read-only. Codex CLI `0.175.0` tested over HTTP with WebSocket and retry disabled.

## Verification

| Check | Result |
| --- | --- |
| Codex CLI local wire stub | PASS: four requests for fixture read, raw patch, local command and final continuation; one request each in HTTP error and interrupted SSE cases. |
| Codex CLI through proxy + synthetic upstream | PASS: same workflow with proxy-owned bearer, signed reasoning replay, and byte-identical raw tool result with compaction enabled. Disposable loopback-only network namespace. |
| Native outbound stream tests | PASS: 11 focused tests, including interleaving, interrupted/incomplete arguments, identities, signed reasoning and size limits. |
| HTTP Responses and recovery | PASS: shared admission, SSE/buffered parity, protocol errors and limits; isolated 401 refresh/resend counts one or two inference sends as configured. |
| Outbound retirement | PASS: 63 focused routing, CLI/auth and action-review tests (synthetic). |
| Session affinity | PASS: expiry, eviction, thread isolation, credential replacement, manual override and stale publication. |
| Full locked Rust gates | PASS on Rust 1.100.0: fmt, strict Clippy, 364 tests including ignored synthetic loopback contracts, and release build. Rust checks used cached dependencies offline. |
| Final release CLI smoke | PASS: Codex CLI 0.175.0 against the release proxy and synthetic upstream in a private network namespace. |
| Documentation | PASS: release binary help and offline CLI checks; Markdown local links/anchors; shell, JSON and TOML examples; default and overridden Compose rendering. |
| Documented HTTP and client examples | PASS: Messages health, catalog, count, buffered JSON and SSE; Codex CLI 0.175.0 with the documented catalog/profile and no client key, against synthetic upstreams. |
| Claude Code 2.1.340 classifier smoke | BLOCKED: the mock routed the failure correctly and the synthetic command did not run, but the client exited nonzero and the full harness criteria were not met. |
| Authenticated live compatibility | Not run; requires separate authorization. Docker files were not modified. |

## Next

- Validate live Responses only when authorized. Native compaction, WebSocket,
  stored continuation, namespaces/tool search, and generic Chat Completions
  remain separate compatibility milestones. Start with native compaction only if
  a supported CLI workflow demonstrates a need.
