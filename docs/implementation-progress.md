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
- Namespace groups may repeat when they contribute different tools. Validation
  checks `(namespace, tool name)` instead of rejecting every repeated namespace;
  tool collisions, nested namespaces, bounds and private fields stay rejected.
  Group order and descriptions are preserved, including across Lite batches.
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
| Rust | PASS: format, strict locked/offline Clippy, 397 locked/offline tests including ignored loopback contracts (0 failed, 0 ignored), and release build. Namespace regression failed with the exact reported error before the fix; full-route preparation preserves repeated groups. |
| Native HTTP | PASS: loopback tests cover pre-output quota rotation, no retry after partial output, filtered metadata, requested model, empty deltas and buffered/SSE parity without terminal output. |
| Codex CLI 0.178.0 | PASS: isolated direct stub, full and Lite proxy runs with synthetic credentials and upstream on the locked/offline release build (0.2.0). Shell, patch, MCP, deferred search, cached/live search declarations and Code Mode were exercised. The GPT-6 workflow changes reasoning ciphertext twice and checks replay on turn two. |
| Documentation and live harness | PASS: 124 local links across 11 Markdown files and all three config examples. Offline fake-gateway checks verify missing-reasoning BLOCKED results and immediate quota stop (one request, remaining cases skipped). |
| Authorized live upstream | PASS on the separate full-lane test listener: JSON, SSE and repeated namespace request (installed service reproduces the original 400); GPT-6 CLI profile shell/patch, MCP/discovery and Code Mode. Conventional CLI catalog routed to the available GPT-6 backend passed direct shell/patch, MCP receipts, `tool_search_call` discovery and cached/live hosted search with progress and citations. |
| Live limitations | GPT-6 Code Mode profile did not emit hosted-search items (search checks failed, not counted as PASS). A direct replay probe returned no encrypted reasoning; live encrypted replay is BLOCKED. A later Code Mode rerun exhausted quota; no further live calls, and live Lite was not executed. No service restart/config change or deployment. CLI 0.175.0 not rerun. |

## Next

- Live Lite and encrypted reasoning need a later authorized run with available
  quota and a model returning reasoning items. The reproducible
  [live smoke](inbounds/codex-cli.md#authorized-live-reproduction) stops on quota
  exhaustion and reports unavailable features separately. Do not repeat live
  inference on exhausted accounts or infer live coverage from synthetic tests.
- Compaction triggers, opaque agent state, media, WebSocket, stored continuation
  and Chat Completions are not supported. The pinned manual compaction path uses
  `compaction_trigger` on `/v1/responses`; do not forward opaque state without
  verifying its upstream contract and ownership.
