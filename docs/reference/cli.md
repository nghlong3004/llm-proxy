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

## Switch providers

With the [combined example](../config/openai-compatible.toml.example) loaded at startup, run

```sh
llm-proxy use example
llm-proxy use --classifier codex
llm-proxy use --classifier example
llm-proxy use codex
```

Plain `use` switches conversations. `use --classifier` switches only recognized
Claude Code [action reviews](configuration.md#action-review). The example ends
with conversations on Codex and reviews on example. A classifier receives the
review context, so choose a provider you trust with that information.
Use the server's state directory. New requests and WebSocket turns pick up
the selection immediately. Start a fresh conversation when switching to avoid
sending history to a different provider. In-flight requests keep their route.
Private files `active-provider` and `active-classifier` persist the two
selections independently across restarts. An unavailable saved classifier
causes review requests to fail. Choose a configured classifier to recover.
The command leaves config.toml and OAuth accounts intact. Use
`llm-proxy accounts use NAME` to prefer a particular account.

Define the same alias on both providers to switch without changing the
client model. The combined example uses `agent`, `sonnet`, `opus` and `haiku`.
A unique direct model ID always selects its owner. The server loads model
maps and keys at startup. Restart after editing them. Codex alone requires
no API key or selection command.

## Request logs

Use a second terminal in the same state directory as the server. The viewer
works offline and reads the retained JSONL files without contacting a provider.

```sh
llm-proxy logs
llm-proxy logs -f --client claude
llm-proxy logs --client codex --provider codex --since 1h --errors -v
llm-proxy logs --model gpt-5.5 --account personal --tail 20
llm-proxy logs --request-id REQUEST_ID --json
docker compose exec proxy llm-proxy logs -f
docker compose exec -T proxy llm-proxy logs --since 1d --errors --json
```

The table shows local time (usually UTC inside Docker), client, provider,
model, account, elapsed time and outcome. A model change appears as
`sonnet → gpt-5.5`. A retry marker means a provider attempt requested
reselection. One terminal record represents one request ID. A client reconnect
may create a separate request. Older records may lack client or model details.

| Option | Behavior |
| --- | --- |
| `-n, --tail N` | Last N matching rows, oldest first. Default 50, maximum 1,000. |
| `-f, --follow` | Poll for completed rows across rotation and server restarts. Use `-n 0 -f` for future rows only. Restart a Docker exec viewer if its container stops. |
| `--since 15m` | Start at a relative time in seconds, minutes, hours or days (`s`, `m`, `h`, `d`). |
| `--client` | `claude`, `codex` or `unknown`. Identification uses client hints and is best effort. |
| `--provider`, `--request-id` | Exact provider name or request ID. |
| `--model` | Exact requested or upstream ID. Use the full ID shown by `-v`. |
| `--account` | Full ID or current name, including earlier attempts. Names come from local registry metadata at viewer startup. Removed accounts show IDs. |
| `--errors` | Terminal request warnings and errors. See raw logs for service and refresh events. |
| `-v, --verbose` | Include full IDs, request type, effort, transport, first output time, usage, error details and attempts. |
| `--json` | One structured request per line with separate `requested_model`, `actual_model` and `attempts`. Mutually exclusive with `--verbose`. |

Filters combine before tail selection. Redirecting output or setting `NO_COLOR`
disables color. The viewer can display account names and IDs. Redact those
before sharing output. See [raw events](configuration.md#reading-request-logs)
for low-level diagnostics.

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
