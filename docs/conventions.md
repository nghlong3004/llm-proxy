# Conventions

- Rust 1.100.0, edition 2024, rustfmt width 100. Format macro bodies manually when
  rustfmt leaves dense statements. Follow responsibility-based `snake_case` modules.
- CLI uses `resource action`: `accounts add <provider> --name NAME`,
  `accounts status [provider]`, `accounts rename OLD_NAME NEW_NAME`, `accounts use NAME`,
  `accounts remove NAME`, and `accounts reset-quota <provider> <ACCOUNT_ID>`.
  Name-based commands also match full UUIDs and unique ID prefixes of at least eight
  characters under the registry lock. `--id` and `--name` disambiguate. Quota resets
  require full UUIDs. Legacy `accounts login/list` and top-level
  `login/status/reset-quota` remain compatible but hidden from normal help.
  Flags use `kebab-case`; TOML uses `snake_case`; finite choices use enums.
  Login providers are `codex` (browser/device-code), `agy` (Google browser OAuth) and
  `claude-web` (sessionKey on stdin, optional `--organization UUID`). AGY and Claude
  Web live usage and quota reset capabilities are unsupported.
  Preserve provider wire field/URL spelling. Architecture owns the module map.
- `accounts status` defaults to offline cached reads; `--refresh` explicitly requests live data.
  `--output-format json` serializes the public status DTO, never raw account storage.
  Unknown/unsupported metrics are not zero; provider windows/capabilities vary.
  Refresh failures preserve cache and return nonzero after printing the report.
- `accounts reset-quota` previews unless `--yes` confirms consuming a banked reset, not buying
  prepaid credits or waiting for a scheduled reset. Mutations are never automatically
  retried. An uncertain outcome may have consumed a reset: explicitly reuse its request
  ID with `--yes --retry REQUEST_ID`; provider idempotency retention is not guaranteed.
  Reset/reconciliation/follow-up errors and uncertain outcomes return nonzero.
- State: `--state-dir` or `LLM_PROXY_STATE_DIR`; default `$XDG_STATE_HOME/llm-proxy`
  or `~/.local/state/llm-proxy`. Commands sharing accounts must use the same state.
- `use <provider>` selects the provider for new inference on the running Unix
  server for that state directory. It changes runtime selection without writing
  configuration. Model mappings live in `model_mappings` grouped by inbound harness.
- Keep configurable defaults in `config.rs` and `config.example.toml`. Client env
  belongs to Claude Code settings, not the proxy's process environment.
- Resolve alias/provider/model execution policy once before account selection;
  providers consume the frozen canonical route and never consult global routing again.
  Omitted reasoning effort differs from explicit `medium`/`none`; AGY currently
  rejects all explicit effort choices rather than dropping their semantics.
- Account use cases depend on focused repository ports, not filesystem Store.
  Keep existing atomic operations and offload synchronous persistence through
  `spawn_blocking`; cloned admission/reset guards belong to blocking jobs until done.

## Checks

`./scripts/check-local.sh` runs fmt, strict Clippy, all tests including ignored
localhost contracts, and a release build. Use `CARGO_HOME=/tmp/llm-proxy-cargo` and
`--offline` when relying on this environment's dependency cache.

```sh
docker compose config --quiet
docker compose build
python3 -I scripts/check-docker.py
python3 -I scripts/check-auto-review.py
python3 -I scripts/check-resources.py --seconds 180 --workers 8
```

Scripts isolate state/accounts/upstreams; classifier smoke tests fail-closed behavior,
not model safety. Exit 2 means blocked/inconclusive. Resource measurements are finite,
not proof of leak freedom. Never use real credentials/quota without authorization.

## Provenance

Codex compatibility references `raine/claude-code-proxy`; account constraints reference
`kapybara-org/zerosub`. Ported schema source/revision is recorded in
`src/adapters/outbound/codex/schema.rs` and [fixture provenance](../tests/fixtures/codex/README.md).
Preserve the [MIT license](../LICENSE) and pinned reference generation instructions.
Native AGY protocol provenance and deliberate differences from its upstream reference
are pinned in [antigravity](antigravity.md); no upstream JavaScript is run or bundled.
