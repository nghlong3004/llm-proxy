# Claude Web

`claude-web` uses an existing Claude.ai session to serve Anthropic Messages
requests through the private web API at `https://api.anthropic.com/`.

## Add a session and route a model

Import your Claude.ai `sessionKey` on stdin as a bare value or
`sessionKey=<value>`. This Bash example disables terminal echo.

```bash
(
  read -r -s -p 'Claude Web sessionKey: ' claude_web_session
  printf '\n' >&2
  printf '%s\n' "$claude_web_session" | llm-proxy accounts add claude-web --name personal
)
llm-proxy accounts status claude-web
```

The proxy verifies account and organization identity. It picks the chat organization
with the most advertised capabilities by default. Use `--organization UUID` to select
an eligible organization. Reimport an expired session to renew the credentials for
the same account and organization.

Merge this route into the same state's `config.toml`.

```toml
[aliases]
sonnet = "claude-sonnet-4-6"

[models."claude-sonnet-4-6"]
provider = "claude-web"
```

Set `default_provider = "claude-web"` and `default_model = "claude-sonnet-4-6"` if
Claude Web should be the default. Use a supporting provider for Claude Code
action review. [Action-review routing](configuration.md#action-review--auto-mode-routing)

Start `llm-proxy serve` with the same state directory and try a text request.

```sh
curl --fail-with-body http://127.0.0.1:18765/v1/messages \
  -H 'content-type: application/json' \
  -d '{"model":"sonnet","max_tokens":128,"messages":[{"role":"user","content":"Reply with hello."}]}'
```

Add `"stream":true` for SSE. Paid chat organizations send the configured canonical
model. Anthropic selects the model for free chat organizations. Responses retain
the client's requested alias.

## HTTP flow

Each request checks the pinned session with `GET /api/bootstrap` and
`GET /api/organizations`. Organization responses may contain both a numeric `id`
and a string `uuid`. Chat requests use the `uuid`. The adapter creates a temporary chat with
`POST /api/organizations/{org}/chat_conversations` and a fresh UUID. A `PUT`
to the conversation sets `settings.paprika_mode`. Base64 images are uploaded as
multipart files to `POST /api/{org}/upload`. The proxy sends the resulting file
UUIDs and a text attachment containing the transcript to
`POST /api/organizations/{org}/chat_conversations/{uuid}/completion`.
The completion always accepts upstream SSE. The session cookie comes from
private account storage. Requests carry `Origin` and the conversation's
`Referer` where applicable.

| Area | Behavior |
| --- | --- |
| Text | The transcript includes system text and role-labeled history in a pasted text attachment. `max_tokens` is passed as `max_tokens_to_sample`, with 8192 as the default when omitted. |
| Streaming | `rendering_mode: messages` translates text and thinking summaries to Anthropic Messages SSE. A complete turn requires `message_stop`. Upstream thinking signatures are discarded. |
| Buffered | `rendering_mode: raw` combines `completion` fragments into a text response. A clean EOF can end a raw stream containing a completion. This mode provides no separate thinking blocks. |
| Images | PNG, JPEG, GIF and WebP in Anthropic base64 image blocks. Each turn accepts up to 16 images. An upload error stops the turn. |
| Thinking | On paid chat organizations, `thinking.type` set to `enabled` or `adaptive`, or a non-`none` reasoning effort, selects `paprika_mode: extended`. Explicit effort `none` disables it. The web mode has no numeric effort or budget field. |
| Tools and structured output | Client tools, tool history, hosted search, structured output and action review are unsupported. Route requests that need those features to another configured provider. |
| Usage | Upstream token fields are used when present. The proxy's count-tokens route uses its local estimate. Account usage refresh and quota resets are unsupported. |

The adapter bounds the completion body before creating a chat or uploading images.
SSE uses the upstream idle timeout and preserves refusal, pause and context-limit
stop reasons. A definite HTTP 401 can reselect an account and mark the rejected
generation as needing login. Permission responses, browser challenges, generic
HTTP 429, transport failures and incomplete SSE frames end the attempt.

## Provenance and checks

The native adapter implements the request flow of [Clewdr v0.13.8 at
`14824f4eae60cedb76f06ee8a235e94d87712f04`](https://github.com/Xerxes-2/clewdr/commit/14824f4eae60cedb76f06ee8a235e94d87712f04),
an AGPL-3.0 protocol reference. [License](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/LICENSE).

- Host, session selection and web headers. [Host](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/config/constants.rs#L13-L30), [bootstrap](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/claude_web_state/bootstrap.rs#L35-L164), [headers](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/claude_web_state/mod.rs#L85-L112).
- Temporary chat creation, settings, image upload, transcript and completion. [Chat](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/claude_web_state/chat.rs#L97-L198), [request transform](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/claude_web_state/transform.rs#L25-L119).
- Streaming and buffered response formats. [SSE transform](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/types/claude_web/response.rs#L35-L115).

Run `cargo test --locked --test claude_web_http -- --include-ignored` for
contracts using disposable state and synthetic loopback responses. An authorized
live smoke passed session import and buffered text generation for
`claude-sonnet-4-6` through `/v1/messages`. Live streaming and image uploads
remain unverified.
