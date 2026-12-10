# CLI reference

[Installation](../installation.md) · [Configuration](configuration.md) · [Codex account guide](../providers/codex.md)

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
llm-proxy accounts add PROVIDER --name ACCOUNT_NAME [--login-method METHOD] [--organization UUID]
```

`--name` is required. Account names are case-sensitive, must contain a
non-whitespace character, and are limited to 200 bytes. Names must be unique
across providers within a state directory. Quote names containing spaces.

| `PROVIDER` | Login and options |
| --- | --- |
| `codex` | `--login-method browser` (default) or `--login-method device-code`. Device code works without a browser callback, for example in Docker. |
| `agy` | Browser only; omit `--login-method` or pass `browser`. |
| `claude-web` | Read a `sessionKey` (bare value or `sessionKey=<value>`, up to 16 KiB for the value) from non-interactive stdin. Do not pass `--login-method`. Optional `--organization UUID` selects an eligible organization instead of the default chat organization. Never put the session key on the command line. |

`--organization` is only accepted for `claude-web`. These commands contact the
provider and store private credentials. `agy` and `claude-web` remain available
for legacy account management only; they cannot serve inference.

### Inspect status

```text
llm-proxy accounts status [PROVIDER] [--refresh] [--output-format FORMAT]
```

- Omit `PROVIDER` to include all accounts, or filter by a case-sensitive provider
  name (`codex`, `agy`, `claude-web`, or another provider present in legacy
  state). An unknown filter is an error.
- The default is an offline metadata/cache read; it does not need working
  credentials or model configuration. `--output-format table` (default) prints
  a Vietnamese table with quota windows and preferred accounts marked `*`.
  Use `--output-format json` for scripts.
- `--refresh` explicitly requests authenticated usage for the matched accounts.
  Only Codex supports live usage; use `accounts status codex --refresh` to avoid
  unsupported entries. Per-account failures can leave cached data in the report
  and give a nonzero exit status. A Codex refresh clears local quota exhaustion
  only if ordinary usage is confirmed available; it does not clear sign-in
  requirements or change the preferred account.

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
before doing anything further. See the [Codex account guide](../providers/codex.md#usage-and-quota-resets).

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

```text
llm-proxy-wrap [--raw | --previews | --human-porcelain] -- PROGRAM [ARG ...]
```

This client executable does not use the server or its configuration and is not
included in the server container. To install it from the checkout after setting
up the [build prerequisites](../installation.md):

```sh
cargo install --path . --locked --root "$HOME/.local" --bin llm-proxy-wrap
```

| Option | Behavior |
| --- | --- |
| No mode flag | Compact recognized human-readable stdout without optional previews. |
| `--raw` | Use the original stdout and stderr streams without capture. The command must still be supported. |
| `--previews` | Also allow supported previews that explicitly mark omissions. |
| `--human-porcelain` | Accept only the exact arguments `git status --porcelain=v1`; format recognized output for humans when eligible. The wrapper does not add `--porcelain=v1`. Without this mode, the porcelain output is passed through. |
| `-h`, `--help` | Print wrapper help. |

The mode flags are mutually exclusive. `--` is required before the program;
all remaining tokens, including flags, become the program and its arguments.
Use the literal supported program spelling (for example, `cargo`, not its
absolute path). Program and arguments must be UTF-8. The wrapper starts the
child once in the caller's working directory with inherited environment and
stdin. It does not invoke a shell or interpret pipes, redirection, or metacharacters;
your own shell still interprets any unquoted shell syntax. Unsupported commands,
including Git `fetch`, `pull` and `push`, are rejected before launch even in raw
mode; invoke them directly if appropriate.

```sh
llm-proxy-wrap -- cargo test --locked
llm-proxy-wrap --raw -- cargo test --locked
llm-proxy-wrap --human-porcelain -- git status --porcelain=v1
```

Only eligible stdout is buffered; stderr is inherited, so capture can change
relative timing. Capture is skipped when stdin or stdout is a terminal, and
common machine-output or watch flags also bypass it. Output over 64 KiB,
unsuccessful runs, invalid UTF-8 and unrecognized output pass through from the
same run. Results are only rewritten when the marked output is shorter. See
[tool-output compaction guide](tool-output-compaction.md) for the shared output profiles.

The wrapper returns the child's exit code (or `128 + signal` on Unix).
Unsupported commands or invalid CLI syntax return `2`, a program not found
returns `127`, another launch error `126`, and child I/O failure `1`.
