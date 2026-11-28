# Current checkpoint

## State

- Opt-in [tool-result compaction](configuration.md#tool-result-compaction) uses
  bounded, pure application strategies shared by inference and token counting.
  Action review and signed reasoning transcripts bypass it. Only fixture-backed
  output profiles are enabled; other command variants pass through. RTK CLI
  provenance and Apache notice are retained; no daemon or engine was imported.
- The separate native `llm-proxy-wrap` CLI runs supported local commands only
  when explicitly invoked. It shares the pure strategies, captures eligible
  stdout up to 64 KiB, preserves stderr and child exit status, and never reruns
  on fallback. Git porcelain human rendering requires a dedicated opt-in.
  Nothing in the server invokes the wrapper, and the image does not ship it.
- Added fixture-backed package-script test output, Maven Failsafe, Git path
  lists, exact `grep`/`rg`/`find` profiles, and explicit-local Docker `ps`,
  `images` and `compose ps` table profiles. The complete requested scope is
  not yet covered; the guide lists the remaining gaps. The root `LICENSE`
  contains both the original MIT notice and the full RTK Apache-2.0 notice.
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
- Linux Docker Compose uses the host network and binds the API directly to
  `127.0.0.1:${LLM_PROXY_PORT:-18765}`. The non-root image defaults to loopback.
  The inspected reference trees ship no Dockerfile or Compose file.
  [Installation](installation.md#docker-compose) · [Pinned references](docker-reference.md)

## Verification

| Check | Result |
| --- | --- |
| Documentation audit | PASS, 15 Markdown files, 88 local links/anchors and 35 shell, TOML and JSON snippets |
| Tool-result compaction | PASS, 111 focused RTK OSS tests; added a failure-context fixture that exposed an upstream omission and passes with the adapted parser. Staged variants were tested before integration. |
| Filter / wrapper extension | PASS, 64 isolated strategy harness tests before final import, then 360 full-suite tests including ignored synthetic loopback checks and explicit subprocess fixtures. Formatting, strict locked offline Clippy and release build passed. A real Git porcelain smoke in disposable state retained all 40 entries (840 → 749 bytes). No authenticated provider was used. |
| Local Docker table profiles | PASS, two standalone synthetic fixtures before import and 362 full-suite Rust tests including ignored synthetic loopback checks after import. Format, strict offline Clippy and locked offline release build passed. The table layouts were not verified against live Docker command output. |
| Compaction example | PASS, a synthetic Cargo output shrank from 567 to 120 bytes, rendered identically 100 times, and kept its rendering when another eligible exchange was appended. Local estimation reported 233 → 90 input tokens and inference/counting parity passed. No upstream cache hit or billing was measured. |
| Vietnamese CLI status | PASS, synthetic Codex and Claude Web accounts and matching JSON fields |
| Native live switching | PASS, disposable process reflected all three providers in `/health` without rewriting TOML. A long state path retained HTTP startup. |
| Release CLI and loopback | PASS, help, empty status, empty-pool routing and clean shutdown |
| Claude Web authenticated smoke | PASS, session import and buffered `claude-sonnet-4-6` text using disposable state and a random loopback port. Live streaming and images remain unverified. |

## Docker evidence

- Final consolidated-license image: PASS, isolated image build, RTK notice in
  `/usr/share/licenses/llm-proxy/LICENSE`, and disposable Docker smoke. Build
  log: `/tmp/llm-proxy-consolidated-docker.O4HKOXW0/build.log`.
- Compose config and isolated image build: PASS on Docker Engine 29.9.3.
  Default and custom ports render with host networking and a loopback bind.
- `python3 -I scripts/check-docker.py`: PASS in disposable project
  `llm-proxy-smoke-7b067020e892`. Verified direct HTTP, non-root private state,
  persistence, hot removal and SIGINT cleanup.
- A separate random-port probe confirmed `/health` on loopback and refused a
  connection to that port on the host's non-loopback IPv4 address. The team VPN
  was not exercised. Existing services and state were untouched.
- Logs are in `/tmp/llm-proxy-docker-review-hivwzcfc`.

## Next

- Before expanding compaction coverage, add representative fixtures for currently
  unsupported wrappers, reporter variants, and local runtime commands. Leave
  unverified formats unchanged.
- Apply the Compose change with the same project and state volume when updating
  an existing deployment. Use a free loopback port. [Docker update](updating.md#docker-rebuild-and-recreate)
- Live provider streaming or upload checks require separate authorization.
