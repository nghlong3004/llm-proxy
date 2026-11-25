# Current checkpoint

## State

- Claude Web is available as an explicit `claude-web` model policy. The account
  command accepts a browser session key on stdin, verifies account and chat
  organization identity, and publishes through the existing atomic
  generation-aware store.
- Replaced the Claude Web adapter with the [Clewdr HTTP flow](claude-web.md#http-flow)
  from v0.13.8 at `14824f4eae60cedb76f06ee8a235e94d87712f04`. It verifies session
  identity on `api.anthropic.com`, creates a temporary chat, updates thinking
  settings, optionally uploads base64 images and posts the transcript as a text
  attachment. It translates both `messages` and `raw` SSE modes.
- Client tools and structured output are unsupported by the new adapter. A
  definite HTTP 401 can reselect an account. Permission responses, generic 429,
  transport and stream failures terminate the attempt.
- The live organizations response supplies a numeric `id` and a separate string
  `uuid`. Session import and inference use the `uuid`. The loopback fixture
  covers this response shape.
- Completion size is checked before creating the chat or uploading files. SSE
  uses the upstream idle timeout and preserves provider refusal, pause and
  context-limit stop reasons.

## Verification

| Check | Result |
| --- | --- |
| `cargo fmt --check` and `git diff --check` | PASS |
| `cargo clippy --all-targets --all-features --locked --offline -- -D warnings` | PASS |
| `cargo test --locked --offline -- --include-ignored` | PASS, 277 tests including nine Claude Web contracts with synthetic state |
| `cargo build --release --locked --offline` | PASS |
| Authenticated Claude Web text | PASS, session import and buffered `/v1/messages` generation with `claude-sonnet-4-6`. Used disposable state and a random loopback port. State removed and proxy stopped. |
| Live streaming and image uploads | NOT RUN, covered by synthetic loopback checks |

## Next

- Live streaming and upload checks require separate authorized requests.
  Agent clients that send tools need a provider that implements client tool calls.
