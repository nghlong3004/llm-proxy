# Proxy configuration

[Proxy example](../config/.local/state/llm-proxy/config.toml.example) ·
[Client examples](../installation.md#configuration-examples) · [CLI](cli.md)

## State directory

The first available path wins.

1. `--state-dir PATH`
2. `LLM_PROXY_STATE_DIR`
3. `$XDG_STATE_HOME/llm-proxy` when XDG state home is nonempty
4. `$HOME/.local/state/llm-proxy`

Keep directories at 0700 and files at 0600. Restart after editing
`<state-dir>/config.toml`. Startup flags override listener settings in TOML.
Account changes apply immediately.

## Top-level keys

| Key | Default | Purpose |
| --- | --- | --- |
| `default_provider` | `codex` | Inference provider |
| `listen_address` | `127.0.0.1` | IP literal. Keep the unauthenticated listener on loopback. |
| `listen_port` | `18765` | Port 1–65535 |
| `log_level` | `info` | `off`, `error`, `warn`, `info`, `debug` or `trace` |

## Codex endpoints

The entire section is optional. These are the defaults:

```toml
[providers.codex]
endpoint = "https://chatgpt.com/backend-api/codex/responses"
account_endpoint = "https://chatgpt.com/backend-api"
```

`endpoint` serves inference and determines the hosted search URL. `account_endpoint`
serves account usage and quota resets. The loader still accepts the old top-level
`codex_endpoint` and `codex_account_endpoint` keys without rewriting the file.
Specifying the same setting in both formats is an error.

**Only use trusted endpoints.** They receive account credentials. URLs require
HTTPS except on loopback and must omit credentials, query and fragment.

## Model routing

The proxy strips a trailing `[1m]` and checks in order

1. Exact `[aliases]` entry pointing directly to a model ID.
2. Registered ID (`[models]` entry or alias target).
3. Configured Claude family alias (`haiku`, `sonnet`, `opus`, `fable`).
4. Recognized ID or alias with a service-tier suffix.
5. A versioned GPT ID, for example `gpt-5.5` or `gpt-6.3-astra`.

Direct GPT IDs work without a config file. They start with `gpt-` and a numeric
version (optionally dot-separated), followed by optional hyphen-separated
lowercase alphanumeric parts, up to 128 bytes total. This checks syntax only;
Codex decides availability and account access. Register other IDs in `[models]`
or as alias targets. Missing mappings and unrecognized IDs return HTTP 400.
For example, `claude-sonnet-4-6[1m]` needs `sonnet = "gpt-6.2-sol"` in `[aliases]`
unless registered explicitly. Responses keep the requested model ID.

`GET /v1/models` lists `[models]` IDs, alias names and alias targets only. An
empty catalog is valid and does not prevent direct GPT requests.

- `-fast` supplies `priority` and `-ultrafast` supplies `ultrafast` when
  `service_tier` is absent. Native Responses forwards an explicit value
  unchanged for the provider to validate.
- `[models."MODEL_ID"]` registers a model. Optional `provider` overrides
  `default_provider`. An exact policy takes precedence over the base model policy.
- `search_model` in that table selects the Messages hosted search model.
  By default, `-luna` becomes `-sol`. [Codex CLI](../inbounds/codex-cli.md) controls native search.

## Action review

`[auto_review]` accepts `model` (default `gpt-6-luna`) and optional `provider`.
Recognized [Claude Code](../inbounds/claude-code.md#action-review) classifier requests
run without session identity or encrypted replay. Errors remain errors.

## Recovery

| Per-request `[recovery]` key | Default | Range |
| --- | ---: | ---: |
| `max_account_selections` | 64 | 1–64 |
| `max_inference_dispatches` | 128 | 1–128 |
| `pre_output_timeout_seconds` | 300 | 1–3600 |

Before output, confirmed quota exhaustion, definite credential rejection or a
pre-dispatch account change may trigger reselection. Generic 429, 5xx, model,
permission, storage and network errors do not. No replay after output or uncertain dispatch.
Codex CLI may retry [WebSocket connection failures](../inbounds/codex-cli.md#connection-failures)
before any inference submission. This uses the client's existing retry settings.

## Reading request logs

Use [the request viewer](cli.md#request-logs) for summaries. For raw events,
match `x-request-id` to `request_id` in stderr or `<state-dir>/logs/proxy.jsonl`.

```sh
grep -aF 'REQUEST_ID' "$HOME/.local/state/llm-proxy/logs/proxy.jsonl"
journalctl --user -u llm-proxy -f -o cat
docker compose logs -f --tail 50 proxy
```

| Event | What to check |
| --- | --- |
| `request_validation_failed` | `stage`, `error.code`, `error.message`, `error.field`, `error.received` and `error.supported`. Indices start at zero. |
| `request_route_selected` (debug) | Requested and routed model IDs when safe to log |
| `upstream_attempt` | Provider, endpoint, transport, effort and actual outbound model when allowlisted |
| `provider_attempt_finished` | Account ID, selection number, dispatch count, timing and outcome such as `reselect` |
| `upstream_response_headers` | HTTP status and time to headers for each send |
| `upstream_websocket_idle_closed` | Why a socket was retired between turns, such as `peer_closed`, `connection_lost` or `pong_timeout` |
| `request_failed` | `upstream_status`, `upstream_parameter`, optional numeric `websocket_close_code` and whether output was `committed`. A stream can fail after HTTP 200. |

Failures have top-level fields. Other events use `fields`. Terminal `elapsed_ms`
covers the full request. Logs omit credentials, prompts, tool payloads and reasoning.
The writer retains the active file and two archives of about 10 MiB each.
Compose separately caps the Docker JSON log at three 10 MB files when the
container is created. The systemd journal uses the host retention policy.
