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
- Baseline `ae3f28b`. References: official Codex `rust-v0.175.0` at
  `e238de1bcd1053af0d24da373a37391f5dd4df63` and cliproxy-rs at
  `5c64274a6fb47544316c5e43bd4a70ff49296e06`.
  [Source paths and decisions](architecture.md#responses-implementation-provenance)

## Verification

| Check | Result |
| --- | --- |
| Pinned Codex CLI `0.175.0` | PASS against a loopback wire stub and the release proxy with synthetic upstream. Cached and live declarations and public search replay passed (two requests each); disabled route returned a capability error with zero upstream requests. Existing tool, Code Mode, error, dropped SSE, reasoning replay and compaction-bypass cases passed. |
| Rust gates | PASS on Rust 1.100.0: format, strict locked/offline Clippy, 385 locked/offline tests including ignored loopback contracts, and locked/offline release build. The tracker and citation tests cover buffered/SSE parity and rejection of opaque output. |
| Docs and script static checks | PASS: Python syntax, TOML snippets, and default/opt-in example configuration. |
| Authorized live check of the existing deployment | Legacy `/v1/messages` returned `200` and `OK`; `/v1/responses` returned `404` from the older running binary before reaching Codex. No restart or credential inspection. Live native compatibility of this build remains unverified. |

## Next

- Run the same native smoke against an authorized deployment of this build.
  Ordinary pinned tool workflows did not need context compaction. The pinned
  manual path sends `compaction_trigger` on `/v1/responses`, not `/responses/compact`;
  defer forwarding until upstream support and opaque-state ownership are verified.
- Media, native agent messages, WebSocket, stored continuation and Chat
  Completions remain out of scope. The inbound guides distinguish client
  settings from [gateway configuration](reference/configuration.md).
