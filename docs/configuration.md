# Configuration and accounts

[Project overview](../README.md) · [Installation](installation.md) · [Updating](updating.md)

[State directory](#state-directory) · [Model routing](#model-routing) ·
[Claude Code setup](#client-configuration-example) · [Account commands](#accounts-and-offline-status) ·
[Quota resets](#quota-reset-and-uncertain-outcomes)

## State directory

All commands sharing accounts must use the same private state directory:

1. `--state-dir PATH` (or `LLM_PROXY_STATE_DIR`).
2. Otherwise `$XDG_STATE_HOME/llm-proxy`, when set.
3. Otherwise `~/.local/state/llm-proxy`.

The configuration file is `<state-dir>/config.toml`. Docker uses
`/var/lib/llm-proxy/state/config.toml` in the persistent volume. A server using a
custom state directory will not see accounts added to a different one.

For an explicit native location:

```sh
llm-proxy --state-dir "$HOME/.local/state/llm-proxy" accounts status
```

Start with [config.example.toml](../config.example.toml); review and merge it into
`<state-dir>/config.toml` rather than overwriting existing settings. The server needs
a default model in config or `serve --default-model MODEL_ID`. Offline account status
does not require a valid model/config, credentials or network access.

Restart the server after config edits. Account additions/removals are visible without
restart. `serve --default-model`, `--listen-address` and `--listen-port` override the
corresponding configuration values for that run.

## Model routing

### Switch the running proxy

Run `llm-proxy use` against the same state directory as the running server:

```sh
llm-proxy use agy
llm-proxy use claude-web
llm-proxy use codex
```

On Unix, the command uses a private socket in the state directory. Run one proxy
per state directory. The directory path must fit the platform's Unix socket
pathname limit for live switching. A successful command selects the provider for all new
inference, including Claude Code action review. In-flight requests keep their
resolved provider and model. `/health` reports the selected provider and its
account readiness. The selection lives in that server process. Each new server
starts from its configured default, alias and model policies.

Add inbound mappings under `[model_mappings.<harness>]`. Each key is an inbound
model ID and each value maps provider names to their outbound model IDs. An exact
mapping takes precedence. Under `claude_code`, family keys such as `sonnet` also
match versioned IDs such as `claude-sonnet-4-6[1m]`. Models declared for the selected
provider can also be used directly. An unmapped request with no model on the
selected provider returns an error.

Use models your account can access. The example file includes Sonnet, Opus and
Haiku mappings for all three providers. [Example configuration](../config.example.toml)

For Docker, run the command inside the proxy container with the same state
directory. The Compose service can be reached with
`docker compose exec proxy llm-proxy use agy`.

### Startup routing

A basic Codex configuration:

```toml
default_provider = "codex"
default_model = "gpt-6.1-sol"
listen_address = "127.0.0.1"
listen_port = 18765
log_level = "info"
```

A request's model is recognized, aliases are resolved, then one canonical provider/model
route is frozen before account selection. Provider choice uses this precedence:

1. An explicit `auto_review.provider` for a recognized action-review request.
2. The effective model's configured `provider` policy (exact model, then applicable
   base-model policy for service-tier suffixes).
3. `default_provider`.

Normal conversations do not use `auto_review` overrides. Unknown, unregistered models
are rejected rather than guessed. Unmapped generic Claude-family names such as
`sonnet`, `opus` or `claude-sonnet-*` use `default_model`; explicit aliases/native model
registrations take precedence. The `[1m]` client suffix is accepted by model recognition
but does not grant an upstream context window.

### Mixed providers

```toml
default_provider = "codex"
default_model = "gpt-6.1-sol"

[aliases]
sonnet = "claude-sonnet-4-6"

[models."claude-sonnet-4-6"]
provider = "agy"
```

Both `sonnet` and the explicitly registered `claude-sonnet-4-6` select AGY. Unmapped
client aliases continue using the default Codex route. Sign in to each provider you
route to; an account for one provider cannot satisfy the other's route.

Model examples in this repository are not entitlement checks. Use canonical IDs your
provider/account actually serves; AGY IDs are not necessarily first-party API IDs.
Register additional models through `[models."MODEL_ID"]`. `GET /v1/models` lists the
configured catalog, not a live inventory of usable upstream models.

Failover keeps the selected provider, canonical model and execution options unchanged.
It never automatically moves AGY requests to Codex, or vice versa.

### Codex execution options

See the Codex guide for Lite and full lanes, service tiers, search and account usage.
[Codex execution options](codex.md#model-and-execution-options)

### Antigravity

Use native browser sign-in and omit explicit reasoning effort from AGY requests.
[Antigravity setup and limits](antigravity.md)

## Claude Web

Import a Claude.ai browser session and register a `claude-web` model route using
[the Claude Web setup guide](claude-web.md).

## Client configuration example

The inbound API is Anthropic Messages-compatible, not a universal coding-agent API.
The following is a **Claude Code-specific example**. For other clients, use their
base-URL settings and verify the protocol/features they send.

Merge these keys into `env` in `~/.claude/settings.json`, preserving other settings:

```json
{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:18765",
    "ANTHROPIC_AUTH_TOKEN": "local",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
    "CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK": "1",
    "CLAUDE_CODE_AUTO_MODE_SERVER": "0"
  }
}
```

Use your configured host port if different. Start a new client session after changing
its environment. These client variables belong to the coding agent, not the proxy
process. `ANTHROPIC_AUTH_TOKEN=local` is a placeholder for client configuration:
**the proxy does not authenticate incoming clients**, and does not forward that value
as a provider credential.

### Action-review / Auto mode routing

For the recognized client action-review request, provider and model can be configured
independently of conversations. For example, with AGY as the conversation default:

```toml
default_provider = "agy"
default_model = "claude-sonnet-4-6"

[auto_review]
provider = "codex"
model = "gpt-6-luna"
```

This requires a separate Codex account. AGY does not support the structured-output
requests used by the documented classifier workflow; do not route that classifier to
AGY. Review errors remain errors and never become synthetic approvals.

`auto_review.model` defaults to `gpt-6-luna`; its provider otherwise follows model/default
routing. Keep the example review model within your account's entitlement. The
client-specific `CLAUDE_CODE_AUTO_MODE_SERVER=0` selects the client-side classifier;
it does not disable permission checks. Changing a client model/configuration does
not prove the resulting classifier is safe.

### Tool-result compaction

```toml
[tool_result_compaction]
enabled = false
previews = false
```

Enable this to compact recognized text from a matched tool call and result.
The proxy never runs the command, rewrites its arguments, or stores the output
for retrieval. Unknown or ambiguous command forms, pipes, quoted arguments,
structured results, signed reasoning history, and action reviews pass through.
The local `/v1/messages/count_tokens` estimate uses the same preparation but is
not an upstream billing count. Changing settings during a conversation may
change the prompt-cache prefix. Previews, where supported, require both flags.

Only the following recognized output profiles are eligible. A command in the
list is not a guarantee of compaction: short, truncated, custom, or ambiguous
output remains unchanged, as does output that would not get shorter.

| Family | Supported profiles |
| --- | --- |
| Tests | Plain-text `cargo test`, `cargo nextest run`, quiet pytest progress (`pytest` or `python -m pytest`), verbose Go test RUN/PASS pairs, Jest suite rows, `vitest run`, Playwright list reporter, Bun/Deno, Gradle test/connected test, Maven Surefire `test`, and sbt ScalaTest/MUnit. Only known progress is removed; non-Cargo/nextest/pytest errors are unchanged. |
| Build / package | Cargo `build`, `check`, `clippy`, `install <crate>`; Gradle `build`; Maven `install`; `pnpm install` with the recognized single-project progress format; `next build`, `ng build`, `basedpyright --verbose`, `pre-commit run`, and `quarto render <file.qmd>`. |
| Git | English `git status`; `git log --format=medium`; `git show --no-patch --format=medium`; completed object progress for `git push`, `pull`, or `fetch` with `--progress`. |
| Search / listings | `rg --no-config --heading --line-number --color=never PATTERN ROOT`, `tree --charset=UTF-8`, `ls -l --time-style=long-iso --color=never --quoting-style=escape`, `wc FILE`, `wc -l FILE`, and `df -lP`. |
| Local Docker | With `docker --host unix:///var/run/docker.sock`, recognized native ASCII tables from `ps`, `images`, and `compose ps` are reprinted with tabs without dropping columns. `logs --timestamps NAME` folds only adjacent identical timestamped `INFO` records. Custom formats and implicit contexts are not compacted. |
| Optional previews | Single Markdown file via `cat` or native `Read` (path only, recognized numbered output), and complete one-file/one-hunk human display from `git diff --color=always`. Plain patches, `head`/`tail`, and JSON are unchanged. |

`npm test` and `pnpm test` also recognize an explicit package-script banner
for Jest, `vitest run`, or Playwright list mode. Maven Failsafe integration tests
can reuse the supported successful Maven test format. Additional exact listing
profiles: `git ls-tree -r --name-only REF`, `find ROOT -type f`,
`grep -rnH PATTERN ROOT`, and `rg --no-config --with-filename --line-number --color=never PATTERN ROOT`.
Unknown package scripts, other reporter modes, and tools not listed here
pass through. Path listings group consecutive paths by directory: for example,
`src/ a.rs b.rs` denotes `src/a.rs` and `src/b.rs`. The pure strategies were validated on
synthetic fixtures before integration. RTK CLI references are pinned to
[16b02ac8](https://github.com/rtk-ai/rtk/tree/16b02ac8fdd8b8ea6e4b7d178d08854b772b165e);
adapted portions retain the RTK Apache-2.0 notice in the root [LICENSE](../LICENSE).
No RTK daemon, engine, subprocess runner, or retrieval code is included.

### Explicit local output wrapper

```sh
cargo install --path . --locked --root "$HOME/.local" --bin llm-proxy-wrap
llm-proxy-wrap -- cargo test --locked
llm-proxy-wrap --raw -- cargo test --locked
llm-proxy-wrap --human-porcelain -- git status --porcelain=v1
```

`llm-proxy-wrap` is a client executable, independent of the server and its
settings. It runs the specified argument vector once, with the caller's working
directory, environment, and stdin, and does not invoke a shell automatically.
It only buffers eligible stdout, forwards stderr unchanged, and returns the
child's exit code (or `128 + signal` on Unix). Output larger than 64 KiB, failed
runs, and unrecognized output are forwarded from the same run without replay.
Capture may reorder stdout relative to stderr. Use `--raw` for scripts or
pipelines that need exact output and timing, and `--previews` only if omissions
are acceptable. Local capture is skipped for interactive terminals.

The wrapper recognizes the shared profiles above where they apply to stdout.
It does not emulate native `Read`, wrap Git `push`/`pull`/`fetch`, or reconfigure
reporters to force compaction. `--human-porcelain` only accepts the exact
`git status --porcelain=v1` invocation; the wrapper does not add that flag
itself. Without this opt-in, porcelain stays machine-readable. Unsupported
commands may be rejected; invoke those directly. The binary is not included in
the server container.

The remaining scope is **not** advertised as compacted: `sbt testOnly` on
Bash request text; additional runner and reporter variants; Go build/vet;
Go/JS/Python lint and package outputs outside the table; additional Gradle,
Maven and sbt build goals; Spring Boot, Make, Just, Task and Mise output;
more Git branch/stash/worktree and local `jj`/`yadm`/`gt` formats; AST search;
`du`, `stat`, `ps`, `systemctl`; other Docker table layouts and Compose logs/build; local SQL,
loopback network clients and dependency/environment reports. Plain patches,
machine-consumed JSON, and already-selected `head`/`tail` ranges stay intact
by design.

## Accounts and offline status

```sh
llm-proxy accounts add codex --name work
llm-proxy status
llm-proxy accounts rename work "work primary"
llm-proxy accounts use "work primary"
llm-proxy accounts remove old-backup
```

Account names are case-sensitive and unique across providers in the same state
directory. Quote names with spaces. `rename` keeps the account ID, credentials and
quota. `remove` removes local access, and the provider manages OAuth grant revocation.

`accounts use` applies to the next request for that provider and survives restart.
The Vietnamese `status` table shows the preferred account first with `*` and lists
each quota window's reset countdown. Failover stays within the provider and can
follow confirmed quota exhaustion, a definite credential rejection before output
or an account change before dispatch.

Both `status` and `accounts status` read cache by default. Pass a provider name to
filter, `--output-format json` for scripts, or `--refresh` for an authenticated usage
read where supported. If refresh fails, the command shows cached data and returns
a nonzero exit code.

Use `--id UUID` for duplicate legacy names and `--name` to force an exact name
match. A unique UUID prefix of at least eight characters works with `rename`,
`use` and `remove`. Quota resets require a full UUID.

For Docker, prefix commands with `docker compose exec proxy`. Use the documented
sign-in method for your provider. [Docker Compose setup](installation.md#docker-compose)

## Quota reset and uncertain outcomes

The countdown in `status` shows the provider's scheduled quota reset. Prepaid
credits are a separate balance. When supported by the Codex account, the command
below previews or spends one banked reset.

```sh
llm-proxy accounts reset-quota codex ACCOUNT_ID             # preview only
llm-proxy accounts reset-quota codex ACCOUNT_ID --yes       # consume a banked reset
```

After a reset outside the proxy, run `llm-proxy accounts status codex --refresh`.
The proxy clears its quota-exhausted state only when Codex confirms ordinary usage
is allowed. Sign-in status and the active account stay as they were.

A timeout after dispatch may mean the reset was consumed. To retry that operation,
reuse the reported request ID.

```sh
llm-proxy accounts reset-quota codex ACCOUNT_ID --yes --retry REQUEST_ID
```

The backend may expire idempotency records. If the result is uncertain or the
follow-up check fails, the command can exit nonzero after a successful redemption.

## Legacy commands

`accounts login` still signs in to Codex; `accounts list` retains its legacy output.
Top-level `login`, `status` and `reset-quota` shortcuts remain available but hidden
from normal help. Prefer the grouped `accounts` commands in new scripts.
