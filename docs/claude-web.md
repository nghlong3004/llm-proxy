# Claude Web

`claude-web` is an outbound provider for the Claude.ai web service. It uses an
existing authenticated session and the proxy's Anthropic Messages endpoint.
The adapter follows Clewdr v0.13.8 and sends private web requests to
`https://api.anthropic.com/`.

## Add a session and route a model

Import the `sessionKey` belonging to your own Claude.ai browser session. Pass the
value, or `sessionKey=<value>`, on stdin. This Bash command reads a pasted value
with terminal echo disabled.

```bash
(
  read -r -s -p 'Claude Web sessionKey: ' claude_web_session
  printf '\n' >&2
  printf '%s\n' "$claude_web_session" | llm-proxy accounts add claude-web --name personal
)
llm-proxy accounts status claude-web
```

The proxy verifies the authenticated account UUID through `GET /api/bootstrap`
and looks up chat organizations. By default it picks the chat organization with
the most advertised capabilities. Pass `--organization UUID` to pick an
eligible organization explicitly. Reimporting a session for the same account and
organization replaces its credential generation atomically. Reimport on session
expiry. The proxy reuses the pinned account and organization on each request.

Add a route in the same state's `config.toml`. This example keeps Codex as the
default and sends `sonnet` to Claude Web.

```toml
default_provider = "codex"
default_model = "gpt-6.1-sol"

[aliases]
sonnet = "claude-sonnet-4-6"

[models."claude-sonnet-4-6"]
provider = "claude-web"
```

To use Claude Web as the default, set `default_provider = "claude-web"` and
`default_model = "claude-sonnet-4-6"` above. If using Claude Code action review,
route it explicitly to a provider that supports structured output, as shown in
[configuration](configuration.md#action-review--auto-mode-routing).
Run `llm-proxy serve` with the same state directory before sending the text request.

```sh
curl --fail-with-body http://127.0.0.1:18765/v1/messages \
  -H 'content-type: application/json' \
  -d '{"model":"sonnet","max_tokens":128,"messages":[{"role":"user","content":"Reply with hello."}]}'
```

Add `"stream":true` for SSE. Register a model ID enabled for your organization.
For paid chat organizations, the canonical model is sent to Anthropic. For free
chat organizations, Anthropic chooses the default model. The client response
uses the model alias from the request.

## HTTP flow

Each request checks the session with `GET /api/bootstrap` and
`GET /api/organizations`. It then creates a temporary chat with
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

The adapter checks each setup response before completion. A definite HTTP 401 can
reselect an account and mark the rejected credential generation as needing
login. A permission response, browser challenge, generic HTTP 429, transport
failure or incomplete SSE frame ends the attempt. Requests use direct HTTPS.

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
