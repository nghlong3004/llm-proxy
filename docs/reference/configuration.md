# Proxy configuration

For API-key routes see [Chat Completions providers](../reference/openai-compatible.md).
The provider ID selects an instance. Codex OAuth applies only to the codex instance.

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
serves account usage and quota resets. Codex is built in. Its optional
`type` field can only be `"codex"`.

**Only use trusted endpoints.** They receive account credentials. URLs require
HTTPS except on loopback and must omit credentials, query and fragment.

## Model routing

Set aliases directly under the provider. A minimal Codex mapping looks like this.

```toml
[providers.codex.models]
opus = "gpt-6.3-astra"
sonnet = "gpt-6.2-sol"
haiku = "gpt-6-luna"
```

[Select a provider](cli.md#switch-providers) to change the active alias map.
Both protocols use the same map. Values are upstream model IDs. To register a
direct-only ID, map it to itself. Aliases cannot point at other aliases.

The proxy strips a trailing `[1m]` and checks in order

1. Exact alias on the active provider.
2. Direct ID registered as a model value. If several providers declare it,
   the active one wins when it declares the ID. Otherwise the request fails.
3. Claude family alias on the active provider (haiku, sonnet, opus or fable).
4. Recognized ID or alias with a service-tier suffix.
5. A versioned GPT ID, such as `gpt-5.5`, on the active provider.

To keep a GPT ID on Codex while another provider is active, include it in
the Codex map. `GET /v1/models` lists the active aliases and registered IDs.
A missing mapping or unrecognized ID returns HTTP 400.

Codex interprets `-fast` and `-ultrafast` as priority and ultrafast when the
client omits service_tier. To override the Messages hosted search model,
map a canonical ID to a search ID under `[providers.codex.search_models]`.
By default, `-luna` becomes `-sol`.

## Action review

Action review defaults to Codex with `gpt-6-luna`, even when conversation
traffic uses another provider. To set a different starting route, use
an explicit provider and a direct ID or an alias from that provider.

```toml
[auto_review]
provider = "example"
model = "haiku"
```

If only `model` is set, it resolves once using the configured `default_provider`
and normal direct-ID ownership. Switching conversations never changes that route.
[Switch the classifier](cli.md#switch-providers) with
`llm-proxy use --classifier <provider>`. Returning to the configured classifier
provider restores its explicit model. For other providers or an omitted model,
the proxy uses the provider's `classifier` alias first, then `gpt-6-luna` for
Codex or the provider's `sonnet` alias for Chat. A Chat provider without either
alias needs an explicit review model. The CLI rejects an unusable selection
before writing it.

Recognized [Claude Code](../inbounds/claude-code.md#action-review) reviews and
their token counts use the classifier selection. Reviews run without session
identity or encrypted replay. Errors remain errors. Verify structured output
support before sending reviews that require a JSON schema to a Chat provider.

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
