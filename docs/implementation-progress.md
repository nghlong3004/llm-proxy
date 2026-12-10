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
  The client still executes all tools. [Fields and client profile](inbounds/codex-cli.md)
- Baseline `5662e51`; changes since `f7c8214` were documentation-only before this
  work. References: official Codex `rust-v0.175.0` at
  `e238de1bcd1053af0d24da373a37391f5dd4df63` and cliproxy-rs at
  `5c64274a6fb47544316c5e43bd4a70ff49296e06`.
  [Source paths and decisions](architecture.md#responses-implementation-provenance)

## Verification

| Check | Result |
| --- | --- |
| Pinned Codex CLI `0.175.0` with bundled catalog | PASS against loopback wire stub and checkout debug proxy: tools/raw patch (four requests each with default and disabled multi-agent), direct namespaced MCP (two), client tool search/deferred tools (three), opt-in Code Mode (two), classified HTTP error and dropped SSE. The proxy mock also verified reasoning replay and native tool-result preservation. |
| Rust gates and final release smoke | PASS: Rust 1.100.0, formatting, strict all-target Clippy, 378 tests including ignored loopback contracts, locked offline release build, and the full stock/opt-in Codex CLI smoke through the release proxy. A separate run without a client key also passed against a synthetic backend. |
| Docs and script static checks | PASS: JSON/TOML snippets, local Markdown links/anchors, Python syntax and whitespace. |
| Authorized live check of the existing deployment | Legacy `/v1/messages` returned `200` and `OK`; `/v1/responses` returned `404` from the older running binary before reaching Codex. No restart or credential inspection. Live native compatibility of this build remains unverified. |

## Next

- Run the same native smoke against an authorized deployment of this build.
  Ordinary pinned tool workflows did not need context compaction. The pinned
  manual path sends `compaction_trigger` on `/v1/responses`, not `/responses/compact`;
  defer forwarding until upstream support and opaque-state ownership are verified.
- Hosted search, media, native agent messages, WebSocket, stored continuation and
  Chat Completions are out of scope. Existing Claude Code and Codex CLI guides
  distinguish client settings from [gateway configuration](reference/configuration.md).
