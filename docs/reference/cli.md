# CLI reference

Use the same [state directory](configuration.md#state-directory) for all commands.
Select it with `--state-dir PATH`. For Docker, prefix commands with
`docker compose exec proxy`. Use `--help` at any command level.

## Server

```text
llm-proxy serve [--listen-address IP_ADDRESS] [--listen-port PORT]
```

Flags override the listener settings in [config.toml](configuration.md) for one run.
The listener defaults to `127.0.0.1:18765` and has no client
authentication. Run one server per state directory.

## Accounts

### Add or renew

```sh
llm-proxy accounts add codex --name personal --login-method device-code
```

Codex is the only login provider. Claude Code connects through the Anthropic
Messages endpoint using the same Codex accounts as Codex CLI.

Browser login (default) uses `http://localhost:1455/auth/callback`.
Use device code for Docker or headless login. Names are unique, case-sensitive
and limited to 200 bytes. Renew with the same name, user and workspace.
Account changes apply to new requests immediately.

### Inspect status

```sh
llm-proxy accounts status
llm-proxy accounts status codex --output-format json
llm-proxy accounts status codex --refresh
```

Status reads cached metadata. The table marks preferred accounts with `*`.
`--refresh` contacts Codex and can clear exhaustion when quota is available.
A failed refresh can return cached data and a nonzero exit code.

### Rename, prefer or remove

```text
llm-proxy accounts rename [--id | --name] TARGET NEW_NAME
llm-proxy accounts use    [--id | --name] TARGET
llm-proxy accounts remove [--id | --name] TARGET
```

Use an exact name, UUID or unique UUID prefix of at least eight characters.
`use` persists a preference subject to eligibility. `remove` deletes local
access only. In-flight requests may finish.

### Reset quota

```text
llm-proxy accounts reset-quota codex ACCOUNT_ID [--yes] [--retry REQUEST_ID]
```

Use the full account UUID. Preview contacts Codex and may update cached usage.
**`--yes` spends one available banked reset.** A usage read can fail after
redemption. Check the outcome and refresh status before retrying. For an
uncertain result, `--yes --retry REQUEST_ID` reuses the recorded ID for that
account and login generation. Provider idempotency records can expire.
