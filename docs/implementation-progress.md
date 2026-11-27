# Current checkpoint

## State

- Quick start and common commands live in both READMEs. The configuration guide
  covers shared routing and account workflows. Provider guides own setup, limits
  and provenance for [Codex](codex.md), [Antigravity](antigravity.md) and
  [Claude Web](claude-web.md).
- The CLI supports account management by name, persistent per-provider account
  selection and Vietnamese `status` with the existing JSON schema. Unix live provider
  selection applies to new requests for the lifetime of the server process.
  [Accounts and routing](configuration.md)
- The model-mapping milestone updated the example and native `config.toml` for
  the three providers. The native update preserved other settings and mode `0600`.
  The installed binary and running services have not been updated by this work.

## Verification

| Check | Result |
| --- | --- |
| Documentation audit | PASS, 15 Markdown files, 88 local links/anchors and 35 shell, TOML and JSON snippets |
| Last Rust milestone | PASS, fmt, strict Clippy, 283 tests with synthetic state and loopback upstreams including ignored tests, and a locked offline release build |
| Vietnamese CLI status | PASS, synthetic Codex and Claude Web accounts and matching JSON fields |
| Native live switching | PASS, disposable process reflected all three providers in `/health` without rewriting TOML. A long state path retained HTTP startup. |
| Claude Web authenticated smoke | PASS, session import and buffered `claude-sonnet-4-6` text using disposable state and a random loopback port. Live streaming and images remain unverified. |

## Next

- Use the updated binary for Vietnamese status, account management and live provider
  switching.
- Live provider streaming or upload checks require separate authorization.
