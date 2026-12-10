# CLI reference

[Installation and updates](../installation.md) · [Configuration](configuration.md)

Codex is the only serving provider. Account commands use the proxy's OAuth
credentials; clients are configured separately for
[Claude Code](../inbounds/claude-code.md) and [Codex CLI](../inbounds/codex-cli.md).

## Global options

- `--state-dir PATH` is accepted before or after subcommands. The lookup order is
  `--state-dir PATH` → `LLM_PROXY_STATE_DIR` → `$XDG_STATE_HOME/llm-proxy` (if
  `XDG_STATE_HOME` is nonempty) → `$HOME/.local/state/llm-proxy`. Pass an explicit
  state directory if neither XDG state home nor `HOME` is available. Use the same
  state directory for serving and account commands.
- `-h`, `--help` prints help at the current command level. For example,
  `llm-proxy accounts add --help` or `llm-proxy help accounts add`.
- `llm-proxy -V` or `llm-proxy --version` prints the binary version.

## Server and live routing

```text
llm-proxy serve [--default-model MODEL_ID] [--listen-address IP_ADDRESS] [--listen-port PORT]
llm-proxy use codex
```

| `serve` option | Value and default |
| --- | --- |
| `--default-model MODEL_ID` | Nonblank provider model ID used as the fallback for unmapped client aliases at startup. No built-in model: set `default_model` in TOML or pass this flag. Choose a model your account can access. |
| `--listen-address IP_ADDRESS` | IPv4 or IPv6 address, not a hostname. Defaults to `127.0.0.1`. Keep host listeners on loopback; the API does not authenticate clients. Use a wildcard only inside an isolated container. |
| `--listen-port PORT` | Integer from `1` to `65535`; defaults to `18765`. |

These flags override the corresponding keys in `<state-dir>/config.toml` for that
run, without writing the file. Restart `serve` to apply configuration changes.
Compose's `LLM_PROXY_MODEL` and `LLM_PROXY_PORT` supply startup flags, not
native binary options. The supplied systemd unit also passes a startup model
flag. See [installation](../installation.md). For account commands and `use`
against Compose state, prefix the command with `docker compose exec proxy`.

`llm-proxy use codex` activates the configured inbound model mappings for new
requests on a running server. `codex` is the only accepted provider. This uses a
private Unix socket in the same state directory; use one server per directory
and keep its path short enough for the socket. In-flight requests keep their
resolved route. Restarting the server restores startup routing. This command
neither reloads TOML nor changes the preferred account.

## Accounts

### Add or renew

```text
llm-proxy accounts add codex --name ACCOUNT_NAME [--login-method METHOD]
```

`--name` is required. Account names are case-sensitive, must contain a
non-whitespace character, and are limited to 200 bytes. Names must be unique
across providers within a state directory. Quote names containing spaces.

Use `--login-method browser` (default) or `--login-method device-code`.
Device code works without a browser callback, for example in Docker. Sign-in
contacts Codex and stores private credentials. For example:

```sh
llm-proxy accounts add codex --name work --login-method browser
# Headless or Docker:
llm-proxy accounts add codex --name work --login-method device-code
```

Use the same state directory as `serve`. Browser login expects the browser to
reach `http://localhost:1455/auth/callback` on the machine running the command.
For Docker, prefix device-code login with `docker compose exec proxy`. If the
provider rejects device login, check ChatGPT's device-login security setting or
use browser login.

To renew an account that needs login, repeat `accounts add codex --name NAME`
with its existing name and sign in to the **same user and workspace**. The
proxy preserves the account ID and updates credentials in place; do not remove
it first. Matching is by authenticated identity, not name alone: signing in to
a different user/workspace with the occupied name is rejected. Successful
renewal restores eligibility and takes effect without restarting the server.
A failed or cancelled authentication leaves the existing account intact.

### Inspect status

```text
llm-proxy accounts status [PROVIDER] [--refresh] [--output-format FORMAT]
```

- Omit `PROVIDER` to include all stored accounts, or pass `codex` to inspect
  serving accounts only. An unknown provider filter is an error.
- The default is an offline metadata/cache read; it does not need working
  credentials or model configuration. `--output-format table` (default) prints
  a Vietnamese table with quota windows and preferred accounts marked `*`.
  Use `--output-format json` for scripts.
- `--refresh` explicitly requests authenticated usage for the matched accounts.
  Only Codex supports live usage; use `accounts status codex --refresh` to avoid
  unsupported entries. Per-account failures can leave cached data in the report
  and give a nonzero exit status. A Codex refresh clears local quota exhaustion
  only if ordinary usage is confirmed available; it does not clear sign-in
  requirements or change the preferred account. The report distinguishes quota
  windows, prepaid credits and banked resets; each window has its own countdown.

### Rename, prefer, or remove

```text
llm-proxy accounts rename [--id | --name] TARGET NEW_NAME
llm-proxy accounts use    [--id | --name] TARGET
llm-proxy accounts remove [--id | --name] TARGET
```

`TARGET` is always positional. By default it matches an exact name or a full UUID
or unique ID prefix (8–36 characters from the UUID, case-insensitive). Ambiguous
matches fail; use `--id` with the full UUID to disambiguate. `--id` restricts
matching to IDs and prefixes; `--name` restricts it to exact names. These are
mutually exclusive switches, not additional value options. `NEW_NAME` is
positional and follows the same rules as `accounts add --name`.

- `rename` keeps the account ID, credentials and quota state.
- `use` saves a provider-scoped preference for new requests; it survives restart
  and does not bypass eligibility or failover rules. It is distinct from
  `llm-proxy use codex`.
- `remove` removes local access, not the provider's OAuth grant. Already sent
  requests may finish.

Account changes are visible to the running proxy without a restart.

### Preview or redeem a banked reset

```text
llm-proxy accounts reset-quota codex ACCOUNT_ID [--yes] [--retry REQUEST_ID]
```

Only Codex is supported. Use the full account UUID exactly as shown in status;
account names and ID prefixes are not accepted. This command contacts Codex even
without `--yes`: it previews availability and can update the local usage cache,
but does not redeem a reset. `--yes` confirms redemption of one banked reset if
available; it does not buy prepaid credits.

If a reset's outcome is uncertain, `--yes --retry REQUEST_ID` explicitly reuses
the recorded ID for the same account and credential generation; without `--yes`
the command still only previews. There is no automatic mutation retry. Provider
idempotency records can expire, and a nonzero exit can mean a successful
redemption followed by a failed usage read. Check the reported outcome and ID
before doing anything further. After a reset outside the proxy, use
`accounts status codex --refresh` to reconcile reported quota. The
[account API endpoint](configuration.md#top-level-keys) is separate from inference.

### Hidden compatibility commands

| Legacy form | Behavior |
| --- | --- |
| `llm-proxy login PROVIDER --name ACCOUNT_NAME [--login-method METHOD] [--organization UUID]` | Same as `accounts add`. |
| `llm-proxy status [PROVIDER] [--refresh] [--output-format FORMAT]` | Same as `accounts status`. |
| `llm-proxy reset-quota codex ACCOUNT_ID [--yes] [--retry REQUEST_ID]` | Same as `accounts reset-quota`. |
| `llm-proxy accounts login --name ACCOUNT_NAME [--login-method METHOD]` | Codex only, with no provider positional; `browser` by default, or `device-code`. |
| `llm-proxy accounts list [--output-format FORMAT]` | Offline legacy listing with its own schema, not a usage report. Uses `table` (default) or `json`; no provider filter or refresh flag. |

These commands are omitted from normal help listings but still accept
`--help`. Prefer the grouped, non-legacy commands in new scripts.

## `llm-proxy-wrap`

The separately installed local wrapper is documented with its
[options, examples and output profiles](tool-output-compaction.md#explicit-local-output-wrapper).
It is not run by the proxy and is not included in the server container.
