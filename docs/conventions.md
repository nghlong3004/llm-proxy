# Conventions

- Use Rust 1.100.0, edition 2024 and rustfmt width 100. Format macro bodies
  manually when rustfmt leaves dense statements. Name modules by responsibility.
- CLI commands use `resource action`. Keep legacy aliases working and hidden from
  main help. Use `kebab-case` flags, `snake_case` TOML keys and enums for finite
  choices. Preserve provider wire spelling. [CLI and configuration](reference/configuration.md)
- Render account status JSON from the public DTO. Keep unknown, unsupported and
  zero distinct. Keep listener defaults in `src/config.rs` and provider defaults in
  the provider's `config.rs`. Keep the three [configuration examples](installation.md#configuration-examples) in sync.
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
python3 -I scripts/check-codex-live-harness.py
```

These checks use disposable state and mock upstreams. Exit 2 means inconclusive.
The resource smoke samples RSS every 100 ms across idle, the first local count,
load and a near-limit request. Use `--output PATH` for JSON.

[Codex mock checks](inbounds/codex-cli.md#isolated-reproduction) require an
isolated Linux network namespace. [Live checks](inbounds/codex-cli.md#authorized-live-reproduction)
spend account quota and require explicit authorization.

## Provenance

Account lifecycle constraints reference `kapybara-org/zerosub`. Keep fixture
regeneration instructions and license notices with the source.
[Fixture contracts](../tests/fixtures/codex/README.md) · [License attribution](../LICENSE)

Historical protocol references for the removed login adapters: Antigravity used
`NoeFabris/opencode-antigravity-auth` at `821f824440b2b7c9ffe96bbdfad9d5cdead2f1de`
and `badrisnarayanan/antigravity-claude-proxy` at `7c672fdc6fa62fcd50e8f75df5644dad6a63c2dc`
(MIT). Claude Web referenced `Xerxes-2/clewdr` at
`14824f4eae60cedb76f06ee8a235e94d87712f04` (AGPL-3.0).

Codex request/header fixtures and schema rules follow the MIT-licensed
`raine/claude-code-proxy` revision `fe107180f7a69c6d63dd4421a6567cf641c1f103`.
Usage and reset wire fields follow `openai/codex` revision
`ee344ca9458351a6ea102795fa73110ad3ede5dc`, in `backend-client/src/types.rs` and
`backend-client/src/client/rate_limit_resets.rs`.
[Account usage adapter](../src/adapters/outbound/codex/account_usage.rs).
Run the synthetic contracts offline with

```sh
cargo test --locked --test codex_account_usage --test http_contract -- --include-ignored
```

The Docker packaging is local to this repository. The loopback defaults were
compared with [raine/claude-code-proxy at `436851f`](https://github.com/raine/claude-code-proxy/blob/436851f940ceb9cfa47972b95e3b7b0115a94d39/src/config.rs)
and the runtime boundaries with [ZeroSub at `b676f54`](https://github.com/kapybara-org/zerosub/tree/b676f545a1aa78b1c92750d45e07611a2fd07c61).
See [installation](installation.md#docker-compose) for usage and
[architecture](architecture.md#resource-ownership) for deployment invariants.
