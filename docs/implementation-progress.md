# Current checkpoint

## State

- Controlled native Codex input preserves supported JSON instead of rebuilding
  it from an Anthropic-style transcript. The gateway still owns the selected
  model/tier, stateless streaming upstream, metadata stripping, bounded encoding,
  credential headers, and signed reasoning verification. The Anthropic adapter
  and existing recovery/admission/affinity policies remain separate and intact.
- Native tools now preserve namespace identity, deferred declarations, client
  tool-search history, raw custom input and structured text results. The stream
  tracker validates item/event life cycles and retains assistant phase and
  `end_turn`; it rejects unknown semantic events rather than silently losing them.
  The client executes local tools. [Fields and client profile](inbounds/codex-cli.md)
- Native hosted search is off by default and opt-in on the resolved non-Lite
  model. The proxy forwards cached/live controls, bounded public search history,
  and citations; only Codex upstream fetches URLs. Model targets come from
  configuration; the routing test uses a synthetic target.
- [Three configuration examples](installation.md#configuration-examples) under
  `docs/config/` share the same loopback port. The proxy example keeps Claude
  family mappings and 1:1 Codex routes; the client examples use `sonnet` and
  `gpt-6.2-sol`. The live search setting is paired with the proxy route opt-in.
  Legacy redirects and overlapping Docker notes were removed; deployment
  provenance remains in the conventions and architecture guides.
- [Protocol source references and implementation decisions](architecture.md#responses-implementation-provenance).

## Verification

| Check | Result |
| --- | --- |
| Pinned Codex CLI `0.175.0` | PASS against a loopback wire stub and the release proxy with synthetic upstream. Cached and live declarations and public search replay passed (two requests each); disabled route returned a capability error with zero upstream requests. Existing tool, Code Mode, error, dropped SSE, reasoning replay and compaction-bypass cases passed. |
| Rust gates | PASS on Rust 1.100.0: format, strict locked/offline Clippy, 385 locked/offline tests including ignored loopback contracts, and locked/offline release build. The tracker and citation tests cover buffered/SSE parity and rejection of opaque output. |
| Documentation examples | PASS: all three templates parse and agree on the loopback routes, live search and model policies; all local Markdown links and anchors resolve. The Rust suite validates the relocated proxy template. |
| Live upstream | Not run for this build. Native Responses and hosted search remain unverified on a real account. |

## Next

- Run the same native smoke against an authorized deployment of this build.
  Ordinary pinned tool workflows did not need context compaction. The pinned
  manual path sends `compaction_trigger` on `/v1/responses`, not `/responses/compact`;
  defer forwarding until upstream support and opaque-state ownership are verified.
- Media, native agent messages, WebSocket, stored continuation and Chat
  Completions remain out of scope. The inbound guides distinguish client
  settings from [gateway configuration](reference/configuration.md).
