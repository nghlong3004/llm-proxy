# Current checkpoint

## State

- [Codex CLI](inbounds/codex-cli.md) uses the native Responses relay. Validated
  fragments, tool inputs and hosted-search progress bypass normalized content
  blocks and the Messages accumulator. Only public fields reach the client.
  Terminal snapshots and streamed items share a bounded view for SSE and JSON.
  Missing item completions are supplied once, never for a partial tool call.
- The resolved route selects the upstream format. Full Responses accepts
  standard requests and lifts a single leading developer `additional_tools`
  batch. Native Lite requires in-band batches and preserves their positions.
  Both enforce catalog bounds, route-specific hosted-search consent, selected
  credential headers and signed reasoning ownership. The [example configuration](installation.md#configuration-examples)
  stays on full Responses for compatibility with ordinary text requests.
- Reasoning ciphertext is provisional until item completion. One envelope binds
  the completed value to the account, login generation, canonical model and item
  ID. Later ciphertext cannot replace it. A mismatched replay is rejected, not
  forwarded to a different account.
- Application recovery and affinity use terminal metadata without reading wire
  payloads. Handshakes stay uncommitted; output prevents replay. The Anthropic
  translator and client-side tool execution remain separate. See [architecture](architecture.md#controlled-native-responses-path)
  and [protocol provenance](architecture.md#responses-implementation-provenance).

## Verification

| Check | Result |
| --- | --- |
| Rust | PASS: format, strict locked/offline Clippy, 396 locked/offline tests including ignored loopback contracts (0 failed, 0 ignored), and release build. |
| Native HTTP | PASS: loopback tests cover pre-output quota rotation, no retry after partial output, filtered metadata, requested model, empty deltas and buffered/SSE parity without terminal output. |
| Codex CLI 0.178.0 | PASS: isolated direct stub, full and Lite proxy runs with synthetic credentials and upstream on the locked/offline release build (0.2.0). Shell, patch, MCP, deferred search, cached/live search declarations and Code Mode were exercised. The GPT-6 workflow changes reasoning ciphertext twice and checks replay on turn two. |
| Documentation | PASS: checked 123 local links across 11 Markdown files and parsed all three configuration examples. |
| Other versions and live upstream | CLI 0.175.0 was not rerun for this change. No authenticated live inference, deployment or service changes. |

## Next

- Real upstream compatibility still requires a separately authorized test.
  The [isolated smoke](inbounds/codex-cli.md#isolated-reproduction)
  does not establish model entitlement or hosted-search availability.
- Compaction triggers, opaque agent state, media, WebSocket, stored continuation
  and Chat Completions are not supported. The pinned manual compaction path uses
  `compaction_trigger` on `/v1/responses`; do not forward opaque state without
  verifying its upstream contract and ownership.
