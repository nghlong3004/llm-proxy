# Conventions

- Use Rust 1.100.0, edition 2024 and rustfmt width 100. Format macro bodies
  manually when rustfmt leaves dense statements. Name modules by responsibility.
- CLI commands use `resource action`. Keep legacy aliases working and hidden from
  main help. Use `kebab-case` flags, `snake_case` TOML keys and enums for finite
  choices. Preserve provider wire spelling. [CLI and configuration](reference/configuration.md)
- Render account status JSON from the public DTO. Keep unknown, unsupported and
  zero distinct. Keep defaults in `config.rs` and `config.example.toml`.
- Use the repository ports and `spawn_blocking` for synchronous persistence.
  Retain admission and reset guards until blocking work completes. The application
  owns routing and captures the route before account selection. [Architecture](architecture.md)

## Checks

`./scripts/check-local.sh` runs fmt, strict Clippy, all tests including ignored
localhost contracts, and a release build. Use `--offline` with cached dependencies.

```sh
docker compose config --quiet
docker compose build
python3 -I scripts/check-docker.py
python3 -I scripts/check-auto-review.py
python3 -I scripts/check-resources.py --seconds 180 --workers 8
```

Smoke scripts use disposable state and synthetic upstreams. The classifier check
verifies fail-closed behavior. Resource measurements cover the sampled interval.
Exit 2 means blocked or inconclusive. Use real accounts only with authorization.
The [Codex Responses smoke](inbounds/codex-cli.md#isolated-reproduction) additionally
requires the pinned Codex CLI and a loopback-only network namespace.

## Provenance

Account lifecycle constraints reference `kapybara-org/zerosub`. Provider guides
record protocol pins and compatibility choices. Keep the fixture regeneration
instructions and MIT notices with the source. [Codex](providers/codex.md#provenance-and-checks) ·
[Antigravity](antigravity.md#provenance) · [Claude Web](claude-web.md#provenance-and-checks) ·
[MIT attribution](../LICENSE)
