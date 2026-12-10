# Proxy configuration reference

This page covers the **proxy's** `config.toml`. See the [CLI reference](cli.md)
for commands, the [Codex provider guide](../providers/codex.md) for outbound
accounts and quota resets, and the [Claude Code](../inbounds/claude-code.md) and
[Codex CLI](../inbounds/codex-cli.md) guides for client settings.

## State directory and precedence

Commands that share accounts must use the same private state directory. The
proxy resolves it in this order:

1. Global `--state-dir PATH`.
2. `LLM_PROXY_STATE_DIR`.
3. `$XDG_STATE_HOME/llm-proxy` if `XDG_STATE_HOME` is nonempty.
4. `$HOME/.local/state/llm-proxy`. If `HOME` is unset and none of the earlier
   options applies, pass `--state-dir`.

The file is `<state-dir>/config.toml`. Keep the state directory private (`0700`)
and the configuration file `0600` on Unix. Review and merge
the [proxy example](../config/.local/state/llm-proxy/config.toml.example) into
existing settings rather than overwriting them. A missing file uses built-in
defaults; unreadable or invalid files are errors. Omitted keys use their built-in
defaults, **not** the example's values. Unknown keys in the fixed schema are
errors, except for the [legacy keys](#legacy-configuration) listed below.

On startup, `serve` loads the file and then applies `--default-model`,
`--listen-address`, and `--listen-port` over the corresponding TOML values for
that process. Those flags do not rewrite the file. Restart the server after
editing TOML; `use codex` does not reload it. The shipped
[systemd unit](../../packaging/systemd/llm-proxy.service) already passes
`--default-model gpt-6.1-sol`, and the container launch commands
[pass their own overrides](#environment-variables-and-deployment).

Account additions, removals, and `accounts use` take effect for new requests
without a server restart. `accounts use` persists an account choice; it is not
`use codex`, which changes model routing in the current server process. Offline
account status does not load `config.toml` or credentials. Live Codex usage
(`accounts status --refresh`) and Codex quota reset commands read and parse the
file on each invocation, validating `codex_account_endpoint` without requiring
a default model or running server.

## Top-level keys

| Key | Type and built-in default | Behavior |
| --- | --- | --- |
| `default_model` | String; **unset** | Required for `serve` after applying flags. Use a nonblank model ID your account supports. Used for unmapped Claude-family names; does not replace an unknown request model. `gpt-6.1-sol` is an example, not a built-in default. |
| `default_provider` | String; `"codex"` | Fallback provider for startup routing. `codex` is the only supported inference provider. `default_backend` is a legacy spelling. |
| `listen_address` | IP address string; `"127.0.0.1"` | An IPv4 or IPv6 literal, not a hostname. Keep native and host-network listeners on loopback. Use a wildcard only inside an isolated container with host publication restricted to loopback. The HTTP listener does not authenticate clients. |
| `listen_port` | Integer; `18765` | `1`–`65535` (`0` is not allowed). `port` is a legacy spelling. |
| `codex_endpoint` | URL string; `"https://chatgpt.com/backend-api/codex/responses"` | Outbound inference POST URL. The separate automatic search endpoint is derived by removing trailing slashes and a final `/responses`, then appending `/alpha/search`. |
| `codex_account_endpoint` | URL string; `"https://chatgpt.com/backend-api"` | Base URL for live usage and quota reset requests; independent of inference. |
| `log_level` | String; `"info"` | `off`, `error`, `warn`, `info`, `debug`, or `trace`. Metadata-only JSON logs go to stderr and `<state-dir>/logs/proxy.jsonl`. `RUST_LOG` does not override this key. |

Both outbound URLs require HTTPS, except that plain HTTP is accepted for
`localhost`, `127.0.0.1`, and `[::1]` (for example, a loopback test stub). Neither
URL may contain credentials, a query, or a fragment. These settings do not
change OAuth endpoints. The proxy sends its own account credentials to the
configured outbound endpoints: leave the defaults in place unless you trust
the destination, and use disposable credentials with test stubs.

The other top-level keys are tables: `aliases`, `models`, `model_mappings`,
`auto_review`, `recovery`, and `tool_result_compaction`, detailed below.

## Model routing

### Startup routing and policies

The proxy recognizes the request's model before choosing one canonical route.
In startup mode it strips a trailing `[1m]` from the input name and looks up an
explicit alias first, then an exact `[models]` registration or `default_model`.
Otherwise generic Claude names (`haiku`, `sonnet`, `opus`, `fable`) and their
versioned `claude-<family>-...` IDs use `default_model`. Built-in Codex IDs and
registered IDs with applicable service-tier suffixes are accepted. `[1m]` is
only a name suffix; it does not grant a larger context window.

| Table / key | Type and built-in default | Behavior |
| --- | --- | --- |
| `[aliases]` | Map from input name to model ID; empty | Targets must be nonblank strings. An alias points directly to a model ID, not another alias. |
| `[models."MODEL_ID"]` | Map from model ID to policy; empty | Adding a table registers an additional model, even if the table has no options. Policy lookup uses the exact target ID or, if no exact policy exists, its base ID with `-fast` / `-ultrafast` removed. Exact and base tables are not merged. |
| `models."MODEL_ID".provider` | String; unset | Inherits `default_provider` unless a route overrides it. Use `"codex"` if set. |
| `models."MODEL_ID".responses_lite` | Boolean; unset | Auto-selects Lite for canonical IDs starting with `gpt-5.6-` or `gpt-6`, and full otherwise. Set `false` for the full lane. Native `/v1/responses` needs a non-Lite route and rejects Lite routes. For Anthropic Messages, Lite disables parallel tool calls; full still honors client restrictions. Hosted web search on Messages uses the full search lane. |
| `models."MODEL_ID".native_web_search` | Boolean; `false` | Permits native Responses `web_search` on this non-Lite target. Forward the client's search options unchanged to Codex; the proxy does not search or fetch URLs. This flag does not grant upstream entitlement and does not affect Anthropic Messages. |
| `models."MODEL_ID".search_model` | String; unset | Model used for hosted search through Anthropic Messages. When omitted, replaces `-luna` with `-sol` in the canonical ID, or keeps the ID when there is no match. Not a native Responses option. |

`-fast` and `-ultrafast` are model-ID suffixes that request `priority` and
`ultrafast` service tiers for ordinary inference and are stripped from the
upstream model ID. They are not TOML keys. The client-facing model remains the
one requested. Use an account-supported model and tier: `GET /v1/models` is a
local catalog (built-ins and configured names/targets), not a capability or
entitlement check. No account switch changes the already-resolved route.

For native Responses, an explicit `service_tier` must exactly match the tier
selected by this routing policy. It cannot override a route or turn on a tier
by itself. Omit it to use just the route policy. Proxy acceptance does not
establish account entitlement for the tier.

```toml
default_model = "gpt-6.1-sol"

[aliases]
sonnet = "gpt-6.1-sol"

[models."gpt-6.1-sol"]
responses_lite = false
```

### Live model mappings

`[model_mappings.<group>]` is empty by default. It maps input IDs to tables of
provider names and outbound IDs, as shown below. Input and target strings must
be nonblank; `codex` is the sole supported target provider. Conflicting targets
for the same input/provider across groups are errors; identical entries are
allowed. Exact matches are found across groups, not restricted to a particular
HTTP protocol. `claude_code` is special only for its Claude-family fallback.
The [proxy example](../config/.local/state/llm-proxy/config.toml.example) also
shows explicit 1:1 Codex mappings. Recognized Codex IDs already route directly,
so those entries are optional.

```toml
[model_mappings.claude_code]
sonnet = { codex = "gpt-6.2-sol" }
opus = { codex = "gpt-6.2-astra" }
haiku = { codex = "gpt-6-luna" }
```

Start the server, then run `llm-proxy use codex` with the same state directory.
On Unix this uses `<state-dir>/proxy.sock`; run one proxy per state directory,
and keep its path short enough for a Unix socket. This selects live routing
for new generation requests in that process; a restart restores startup
routing. In-flight requests keep their route. Live routing tries, in order:

1. An exact mapping for the request model (after stripping `[1m]`).
2. A native Codex ID, a model explicitly owned by `codex`, or a target already
   present in the Codex mappings.
3. A family match in `model_mappings.claude_code`, e.g. `sonnet` for
   `claude-sonnet-4-6[1m]`.
4. Ordinary startup resolution if it yields a valid route on the selected provider.

A recognized model with no usable route returns an error. Mapping-only names
appear in the local catalog even before activation, but mappings do not affect
startup routing. Local token counting recognizes the catalog without routing a
generation or checking provider capabilities.

### Action review

| `[auto_review]` key | Type and built-in default | Behavior |
| --- | --- | --- |
| `model` | String; `"gpt-6-luna"` | Review model or alias. Must be nonblank and resolve at startup. An omitted key or empty table keeps the Luna default. Explicitly choosing an alias that resolves to `default_model` (e.g. an otherwise unconfigured `sonnet`) follows that model instead. |
| `provider` | String; unset | Overrides the review model's `provider` policy and then `default_provider` when set. Use `"codex"` if set. |

Startup overrides apply only to recognized Anthropic Messages action reviews:
non-streaming requests with no tools and the exact classifier system-prompt
prefix expected by the adapter. The original request model still has to be
recognized. These keys do not configure permissions or tag ordinary
conversations. With `use codex` active, the live route is chosen from
the **original request model**, bypassing both `[auto_review]` route overrides.
The request is still handled as a review: it does not reuse session/cache
identity or replay encrypted reasoning. Errors remain errors, never approval
verdicts. See [Claude Code setup](../inbounds/claude-code.md) for client-side
classifier settings.

## Recovery

| `[recovery]` key | Default | Inclusive range | What counts |
| --- | ---: | ---: | --- |
| `max_account_selections` | 64 | 1–64 | The initial selection and any reselections, including after an account change. |
| `max_inference_dispatches` | 128 | 1–128 | Actual inference sends, including a same-account resend after a definite HTTP 401. OAuth refresh and preparation do not spend sends. |
| `pre_output_timeout_seconds` | 300 | 1–3600 | Seconds from application generation preflight until the first semantic generation event. Handshake pings and quota metadata do not commit the request. |

These are integer limits for one proxy request, shared across all attempts;
independent upstream I/O timeouts still apply. Only confirmed quota exhaustion,
definite credential rejection, or a pre-dispatch account change can trigger
reselection before output. Generic 429s, permission or model errors, transport
errors, upstream 5xx and storage errors do not qualify. The proxy does not
replay after output or when dispatch is uncertain. A client retry is a new
request with its own budget.

## Tool-result compaction

| `[tool_result_compaction]` key | Type and built-in default | Behavior |
| --- | --- | --- |
| `enabled` | Boolean; `false` | Enables filtering of eligible matched tool-result text in Anthropic Messages generation and local `count_tokens`. Native Responses transcripts, action reviews, and transcripts with signed reasoning bypass the filter. |
| `previews` | Boolean; `false` | Allows additional, deliberately lossy human-readable previews where supported. No effect unless `enabled = true`. |

See [supported profiles, examples, and the independent local wrapper](tool-output-compaction.md).

## Environment variables and deployment

| Owner | Variables or settings | Effect |
| --- | --- | --- |
| Proxy process | `LLM_PROXY_STATE_DIR`, `XDG_STATE_HOME`, `HOME` | State directory precedence described above. The binary does not load a `.env` file. |
| Legacy Antigravity login | `LLM_PROXY_AGY_CLIENT_ID`, `LLM_PROXY_AGY_CLIENT_SECRET` | Set both or neither. Both must be UTF-8, nonblank, at most 1,024 bytes each, and contain no control characters. With neither set, login uses the pinned reference/cache. No effect on serving. |
| Outbound HTTP library | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` (also lowercase) | Standard reqwest transport environment; not proxy routing or listener settings. Legacy Claude Web session verification explicitly disables proxy discovery. |
| Docker Compose | `LLM_PROXY_PORT`, `LLM_PROXY_MODEL` | Compose interpolates its environment (including a Compose `.env`) into `serve --listen-port` and `serve --default-model`. Unset or empty values use `18765` and `gpt-6.1-sol`. The native binary does not read these variables. |
| Claude Code client | `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_AUTO_MODE_SERVER`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK`, `ENABLE_TOOL_SEARCH` | Client URL, placeholder auth, classifier selection, traffic and tool discovery settings; not read by the proxy. |
| Codex CLI client | `CODEX_HOME`, the client's `config.toml`, and any client-configured `env_key` | Client data directory, provider/model options and optional client auth token; not proxy TOML. Incoming client tokens are not used as upstream credentials. |
| Smoke scripts | Disposable child environments | [`check-docker.py`](../../scripts/check-docker.py) supplies its own Compose port/model. [`check-auto-review.py`](../../scripts/check-auto-review.py) supplies an isolated `CLAUDE_CONFIG_DIR`, sets `DISABLE_AUTOUPDATER`, and uses a mock client token. [`check-codex-responses.py`](../../scripts/check-codex-responses.py) supplies `CODEX_HOME` and `CODEX_SYNTHETIC_TOKEN` to its test client. These are not required server settings. |

The [shipped Compose service](../../compose.yaml) uses host networking, passes
`--listen-address 127.0.0.1`, and mounts the named volume at
`/var/lib/llm-proxy`. The [image](../../Dockerfile) sets
`LLM_PROXY_STATE_DIR=/var/lib/llm-proxy/state`, so the config is
`/var/lib/llm-proxy/state/config.toml`. The stock Compose command overrides all
three listener-address, port and default-model TOML keys; changing Compose
environment inputs requires recreating the container. The image's default
command also supplies all three flags if used outside Compose.

## Fixed runtime limits

These are implementation limits, **not** TOML keys. See [architecture](../architecture.md)
for resource ownership.

| Resource | Fixed limit |
| --- | --- |
| Shared inference and token-count admission | 32; overload returns `503` |
| Inbound request body / upstream SSE frame / retained generated content | 32 MiB / 8 MiB / 16 MiB |
| Request upload / upstream inference connect / upstream inference headers or idle read | 30 s / 15 s / 300 s |
| SSE heartbeat interval | 15 s |
| Codex token-preparation jobs / tracked OAuth refresh tasks | 32 / 64 |
| Confirmed Codex quota exhaustion without a reset timestamp | 60 s fallback cooldown |
| Metadata logging | Lossy 1,024-record queue; active JSONL file plus two archives, approximately 10 MiB each |

## Legacy configuration

`default_backend` and `port` are aliases for `default_provider` and
`listen_port`, respectively; use only one spelling per key. The following
obsolete tuning keys are accepted but ignored: `agy_endpoint`,
`agy_max_output_tokens`, and `agy_thinking_budget`. `agy` and `claude-web`
entries in `model_mappings` are dropped, including inputs left with no targets.
They are not valid values of `default_provider`, `models."MODEL_ID".provider`,
or `auto_review.provider`. Replace old model IDs and alias targets as needed;
the proxy does not rewrite the file or migrate accounts. Legacy accounts remain
administrable but cannot serve inference.
