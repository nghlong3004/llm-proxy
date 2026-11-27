# Current checkpoint

## State

- `status` and `accounts status` display Vietnamese account cards grouped by
  provider. The active account comes first. Alerts precede quota windows, each
  with its own reset countdown. The JSON format keeps the existing schema.
- Accounts can be renamed, removed and selected by name. New labels must be unique
  across providers in the same state directory. Existing ambiguous labels can be
  resolved with `--id`. Rename preserves credentials and quota metadata.
- `accounts use NAME` persists the provider's active account for new requests. The
  ordinary selection and failover rules skip unavailable accounts. A replacement
  stays active while healthy. Provider selection remains independent.
- `llm-proxy use codex|agy|claude-web` changes the provider for new inference
  on the running Unix proxy for the same state directory. The private control
  socket confirms the change. In-flight routes and account failover stay
  provider-scoped. The selection lasts for the server process.
- `[model_mappings.claude_code]` defines Sonnet, Opus and Haiku targets for all
  three providers. The example and the machine's native `config.toml` contain
  the same mappings. The native update preserved existing settings and mode 0600.
- The installed binary and running services have not been changed by this
  implementation. The existing installation predates `use`.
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
| `cargo test --locked --offline --no-fail-fast -- --include-ignored` | PASS, 283 tests with synthetic state and loopback upstreams. Covers Vietnamese status ordering, independent quota resets, JSON compatibility, and account failover. |
| Status CLI with synthetic accounts | PASS, inspected Vietnamese Codex and Claude Web output and verified the structured JSON on the same fixture. |
| `cargo build --release --locked --offline` | PASS |
| Native config copy and live switching | PASS on a disposable loopback process. All three selections updated `/health` without rewriting TOML. Long state path retained HTTP startup. No provider account or live generation was used. |
| Authenticated Claude Web text | PASS, session import and buffered `/v1/messages` generation with `claude-sonnet-4-6`. Used disposable state and a random loopback port. State removed and proxy stopped. |
| Live streaming and image uploads | NOT RUN, covered by synthetic loopback checks |

## Next

- Use the updated binary for Vietnamese status, account commands and live provider
  switching. The installed binary and services were not updated.
- Live streaming and upload checks require separate authorized requests.
  Agent clients that send tools need a provider that implements client tool calls.
