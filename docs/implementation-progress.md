# Current checkpoint

HTTP Responses now maps a recognized Chat `system_message_position` 422
to 400 before streaming. Logs retain the upstream status. The loopback
regression failed before the fix. Formatting, strict Clippy, 309 tests
including ignored contracts and the locked release build passed.
With default retries, isolated Codex CLI 0.180.0 against the release proxy
and a synthetic vLLM endpoint made one attempt instead of six for that
rejection and still made six for an unknown 422. Embedded SSE errors and
Messages status handling are unchanged. With `single_system_message` enabled,
streaming and a two-turn read-only tool call passed the strict mock.
Live vLLM compatibility still needs a configured endpoint.

[Classifier selection](reference/configuration.md#action-review) uses its own
private preference. Release loopback probes confirmed that switching chat keeps
the configured classifier alias on its provider and preserves an explicit
`gpt-6-luna`. Claude Code 2.1.358 denied execution after a synthetic classifier
error. Each request reads one preference at most. Keep atomic file replacement
and a fresh read for immediate cross-process visibility. Linux
[inotify](https://man7.org/linux/man-pages/man7/inotify.7.html) can lose events
on overflow. Rust [notify](https://docs.rs/notify/latest/notify/#known-problems)
also documents filesystem and Docker limitations.

[Chat history](reference/openai-compatible.md#compatibility) now groups
interleaved assistant text and tool calls in a single turn, following the
[LiteLLM adapter](https://github.com/BerriAI/litellm/blob/af0e5fda2e66a4ff370a6217646ecf7d3aa39e63/litellm/llms/anthropic/messages/adapters/transformation.py#L870-L970).
Text retains whitespace and call IDs retain their order. Chat cannot represent
the original positions of tool calls within text. The new loopback regression
reproduced HTTP 400 before the change. Rustfmt, strict Clippy, 308 tests
including ignored contracts and the locked release build passed. JSON and
SSE tests covered mixed parallel calls and reversed results. An isolated
release mock received identical history for vLLM counting and inference
with text following a tool call. Duplicate plain function declarations
remain a separate issue.

Claude Code 2.1.358 read a randomized disposable file in two turns on both
the release Chat loopback mock and the live Codex route (sonnet mapped to
gpt-6.2-sol). The live check used a temporary release gateway with the normal
account store and a migrated config copy. A synthetic mixed history with two
parallel results returned HTTP 200. In call order the answer matched. With
reversed results it missed twice, including one confirmed reversed answer.
The Chat mock verified the text and IDs on the wire. Live Chat remains untested.
The user migrated the native config to [providers.codex.models] and set
Codex action review to gpt-6-luna. The systemd user service was restarted
with the new release. The running executable matched the locked build,
health reported ready with three usable accounts and the catalog listed
all four Claude aliases.

Full-history translation moves text, tool payloads and completed JSON arrays
and releases normalized history before encoding Chat requests. With a synthetic
8 MiB text message on loopback the median of three 15-request medians fell
from 55.6 ms to 41.8 ms. Median process peak RSS through that workload rose
from 99 to 104 MiB. No memory savings established. The Chat and tokenizer
request limits are now 32 MiB. A 17 MiB Chat request passed. An 18 MiB
request expanding past 32 MiB returned 400 and a 33 MiB input returned 413,
both before dispatch.

The Codex mock script now uses the client version for reporting only. Installed CLI 0.180.0
passed isolated stub, release HTTP and WebSocket checks. An HTTP run with the
same binary reporting a synthetic prerelease version also passed.

[Tool screenshot scaling](reference/openai-compatible.md#tool-screenshot-history)
is opt-in per Chat provider and shared with vLLM preflight. The release binary
sent 3 originals, 7 half-size and 20 quarter-size images from 30 synthetic
910 × 1999 PNGs to an isolated loopback mock. Median round-trip across three
requests was 353 ms enabled and 17 ms disabled on this host. No image cache.
The active configuration and service are unchanged. Live scaled inference
and visual accuracy remain unverified. Enable only on the intended provider
when deploying an updated build.

Messages on Chat routes now preserve tool screenshots with numbered references
after parallel results, forward temperature, top_p and stop sequences, and
request streaming usage by default. Final reported usage overrides local
estimates. Missing usage falls back to estimated input and output. Raw INFO
logs include translation counts and token source. The optional vLLM preflight
counter is disabled by default. See [capabilities](reference/openai-compatible.md#optional-capabilities).
Loopback tests cover translated images, MCP schemas, sampling, missing and
invalid usage, cached tokens, and tokenizer fallback. The running gateway previously returned
404 on /tokenize and denied /v1/tokenize. Leave provider tokenization disabled
there until a compatible endpoint is available.

[Chat Completions](reference/openai-compatible.md) supports named API-key instances,
Messages and full-history Responses, including independent WebSocket creates.
Native Codex keeps its OAuth path. The [use command](reference/cli.md#switch-providers)
switches provider model maps for new requests. A loopback CLI contract verified both
clients switching from Codex with no accounts to a compatible mock and back
without restarting the server or rewriting config.toml. Rust 1.100.0 formatting, strict Clippy,
305 tests including ignored loopback contracts and the locked release build passed.
Model mappings live under providers.<id>.models. Migrate existing configuration
before upgrading. Compatible requests forward only client-supplied token limits.
The release binary passed an isolated environment-key smoke with a compatible provider
redirected to loopback, an empty account registry and both HTTP protocols.
Docker image build and isolated Compose smoke passed. Both private overrides
passed config validation. A disposable container received a synthetic environment
key and switched providers using the generic example. Test volumes were removed.

An authorized live check with disposable state reproduced HTTP 422 when a
system message followed a user turn. The same request passed after enabling
[`single_system_message`](reference/openai-compatible.md#optional-capabilities).
The option moves later instructions to the first message for strict chat templates.
Default routing and message order are unchanged. A recognized rejection now
reports a static hint without exposing the upstream body or retrying.
Claude Code passed an instruction check with tools declared. Both HTTP protocols
passed live two-turn streaming function calls with synthetic tool results.
The [effort map](reference/openai-compatible.md#reasoning-effort) applies once
per configured upstream model. An isolated release check reproduced an SSE
validation error on one model, then confirmed the mapped effort succeeded
while the second model kept its original level. Verbose logs now report the
configured model and emitted effort. An output budget exhausted entirely by
reasoning produced an incomplete response without disclosing private reasoning.
Codex CLI 0.180.0 declares namespaces even with hosted search disabled.
Compatible translation now handles single-level JSON function namespaces and
restores declared identities on streamed and buffered calls. The [HTTP client
example](config/codex-chat.toml.example) passed authorized live read-only
fixture checks on two models using a disposable proxy container. The CLI ran
on the host. Its nested container sandbox could not start the command.
Interactive chat and structured thread titles passed with structured_output
enabled. Unknown model IDs can trigger a client metadata warning. Code Mode
custom tools still require native routing. Native Codex was not tested live.

The compatible adapter accepts complete function calls ending in `stop` after
validating their IDs, names and JSON arguments. An isolated release passed
four live forced-tool checks through the QA Messages adapter (JSON and SSE
on two models) and two live Judge checks with synthetic inputs. One upstream
returned `stop` and the other returned `tool_calls`. The updated local image
passed the isolated Compose smoke. The running service still needs a manual
update to pick up the fix.

Version 0.2.1 locks pin-project-lite 0.2.19 and the serde crates at 1.0.230.
The [installation guide](installation.md#updating-and-rollback) covers editing
the active config on native systems and in the Compose volume.

The application resolves aliases, model policies and review overrides. Codex
owns endpoint defaults, direct GPT ID recognition, tier suffixes and search model
selection. The [nested provider settings](reference/configuration.md#codex-endpoints)
are optional. Legacy configuration now requires manual migration. The catalog lists configured
models and aliases only, not every directly usable GPT ID.

HTTP inbounds are grouped by protocol family: `anthropic/` owns Messages and
counting, `openai/` owns Responses and its client WebSocket. The shared HTTP
listener requires both adapters. Persistence and bounded HTTP/SSE framing are
outbound adapters. Codex owns OAuth, translation and native relay. [Login](reference/cli.md#add-or-renew)
is Codex-only. Startup checks configured providers against the provider registry.

[Codex CLI](inbounds/codex-cli.md) relays native Responses over HTTP/SSE or
WebSocket. Native requests preserve explicit `service_tier` values. Idle upstream
sockets answer Pings and use a 30 s heartbeat with a 5 s Pong timeout. A lost
socket requires full input to reconnect. Transient upstream handshake failures
allow native Codex CLI retry only with zero inference dispatches across all
selected accounts and no output. Codex CLI controls backoff and HTTP fallback
with WebSocket enabled. A failed write or a close after submission remains
terminal even before the first output.
[Claude Code](inbounds/claude-code.md) translates Messages to full Responses.
Both paths preserve tool output. The [examples](installation.md#configuration-examples)
use `gpt-6.3-astra` directly in Codex and via Opus in Claude Code.
Serving requires no default model. Unmapped Claude families return HTTP 400.

## Codex quota failover

Native full requests with other input now omit signed reasoning from other
accounts after validating the model and item ID. Invalid signatures and stale
logins on the selected account still fail. Codex CLI owns reconnect and
full input recovery after `previous_response_not_found`. Messages keeps its
existing summary fallback.

## Local token estimates

Bootstrap supplies a provider-independent byte estimate for Messages. Counting
validates model recognition without requiring a provider, account or network.
Both providers use it for initial and missing Messages input usage. Codex also
uses it for hosted search output. Native Responses still relies on upstream usage.

## Request logs

[Request logs](reference/cli.md#request-logs) join dispatch, attempt and terminal
records by request ID. The reader follows the retained JSONL files across
rotation. The application filters before taking the last N matching requests.
The CLI owns table and JSON presentation. No server endpoint or database is
required. Account names are resolved locally when opening the viewer.
Older records may omit client, actual model or WebSocket close code. The
writer discards close reason text and records numeric codes when available.

## Previous verification before compatible providers

| Check | Result |
| --- | --- |
| Rust | PASS. Formatting, strict Clippy, 270 tests including ignored loopback contracts and locked release build. |
| WebSocket recovery | PASS. Isolated Codex CLI 0.179.0 recovered after an upstream upgrade returned 503. With repeated upgrade failures and default client settings, the CLI completed over HTTP with one inference dispatch. The interactive TUI displayed the answer after a transient failure. Loopback contracts cover connection loss, Retry-After, 403, 429 and a failed upgrade after quota reselection. |
| Viewer | PASS. Offline historical records, filters, interleaved attempts, follow during rotation and restart without duplicate IDs. |
| Docker | PASS for the request viewer before the handshake change. Compose config, image build and isolated smoke including Docker log retention. Disposable volume removed. |
| Codex CLI | PASS. 0.179.0, isolated loopback HTTP and WebSocket, two-account quota recovery, native client detection, close code 1011 before and after output, one dispatch per dropped stream and private reason exclusion. |
| Direct Codex comparison | Mock upstream. An early or partial WebSocket close caused a new create without the proxy. Repeated closes exhausted five retries then switched to HTTP. Closing after an output item completed produced duplicate messages. Through the proxy the dispatched request failed once. A separate resume succeeded. |
| Claude Code | PASS. 2.1.352 against a mock upstream. Interactive /context made 36 successful counts. Conversation requests showed the alias mapping. Follow-up chat succeeded and a classifier failure denied execution. |
| Resource smoke | PASS. Eight workers for 15 s. RSS 11.18 MiB cold, 11.23 after one count, 23.78–54.73 sampled under load. A near-limit request peaked at 209.18 MiB with 178.63 after 30 s idle. |

## Earlier checks

| Check | Result |
| --- | --- |
| Native install | PASS. Rust 1.100.0 installed 0.2.1 in a temporary root without warnings. Health and model catalog verified after a config edit and restart on loopback. |
| Installation guide | PASS. Local links, shell syntax, JSON and TOML examples, Compose config. |
| Docker editor | PASS. First use and repeat edits persisted aliases across automatic restarts in a disposable Compose project using the existing local image. |
| Live Codex CLI | PASS. 0.179.0 with `gpt-6.3-astra` on HTTP and WebSocket. Two real accounts and live inference, with a pre-dispatch quota error injected on the tool result in a disposable registry. Both full requests carried signed reasoning, the call and its result. The second account returned the expected answer. |
| Direct live HTTP probes | The first account could not use `gpt-5.5`. A minimal `gpt-6.3-astra` request returned HTTP 400. The native CLI requests above succeeded. |

## Follow-up

- No authenticated provider tests were run for the viewer or handshake recovery.
  Earlier builds did not record close codes for two observed disconnects.
  Check `llm-proxy logs --errors -v` for the numeric code on a future failure.
- With authorization, check a live Codex continuation after an idle interval.
- Natural quota exhaustion was not exercised. The live test used an injected
  `usage_limit_reached` signal to avoid draining an account.
- Profile JSON allocations on large messages if peak RSS remains a concern.
