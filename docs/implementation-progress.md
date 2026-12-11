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
- Native input now accepts the pinned GPT-6 Code Mode profile's single leading
  developer `additional_tools` catalog. Ingress lifts its declarations intact
  into full Responses `tools` and preserves `reasoning.context`. Mixed or
  incremental catalogs, private state and configured Lite upstream routes remain
  rejected. No model-specific routing override or tool execution was added.
- Native hosted search is off by default and opt-in on the resolved non-Lite
  model. The proxy forwards cached/live controls, bounded public search history,
  and citations; only Codex upstream fetches URLs. Model targets come from
  configuration; the routing test uses a synthetic target.
- [Three configuration examples](installation.md#configuration-examples) under
  `docs/config/` share the same loopback port. The proxy example keeps Claude
  family mappings and 1:1 Codex routes; the client examples use `sonnet` and
  `gpt-6.2-sol`. The live search setting is paired with the proxy route opt-in.
  Documentation is grouped by task: installation includes updates/rollback;
  `inbounds/` owns client setup; `reference/` owns CLI/accounts, model policies,
  and compaction/wrapper options. The former provider guide and update page are
  merged into those owners. Account docs explain the existing in-place renewal
  through `accounts add` without deletion. Obsolete guides are removed; source
  comments and LICENSE retain implementation attribution.
- [Protocol source references and implementation decisions](architecture.md#responses-implementation-provenance).

## Verification

| Check | Result |
| --- | --- |
| Pinned Codex CLI `0.175.0` | PASS through the release proxy with synthetic upstream: bundled `gpt-6.2-sol` Code Mode declaration prefix and custom-result replay (two requests), plus the existing `gpt-5.5` tool, namespace, discovery, hosted-search, opt-in Code Mode and error cases. Reasoning context and full-lane header isolation are asserted. |
| Rust gates | PASS on Rust 1.100.0: format, strict locked/offline Clippy, 388 locked/offline tests including ignored loopback contracts, and locked/offline release build. New cases cover exact catalog/grammar preservation, bounds, ambiguous/private prefix rejection and hosted-search admission after normalization. |
| Documentation consolidation | PASS: 11 Markdown files including the root README; all local links/anchors, TOML/JSON snippets and three examples validate. No obsolete provider guides, removed-page links or old version claims remain. Formatting, 22 CLI tests and 14 account-store tests pass; no runtime behavior changed. |
| Live upstream | Not run for this build. Native Responses and hosted search remain unverified on a real account. |

## Next

- Run the same native smoke against an authorized deployment of this build.
  Ordinary pinned tool workflows did not need context compaction. The pinned
  manual path sends `compaction_trigger` on `/v1/responses`, not `/responses/compact`;
  defer forwarding until upstream support and opaque-state ownership are verified.
- Media, native agent messages, WebSocket, stored continuation and Chat
  Completions remain out of scope. The inbound guides distinguish client
  settings from [gateway configuration](reference/configuration.md).
