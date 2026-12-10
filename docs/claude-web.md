# Claude Web

Claude Web no longer serves inference. This guide covers legacy account management only.

## Add or renew an account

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

Session import checks identity with `GET /api/bootstrap` and `GET /api/organizations`.
It uses the organization UUID, not its numeric ID. Account status is available
without contacting Claude.ai; live usage refresh and quota resets are unsupported.
[Model routing migration](configuration.md#migrate-from-retired-inference-providers)

## Provenance and checks

The legacy session verifier follows the identity checks in [Clewdr v0.13.8 at
`14824f4eae60cedb76f06ee8a235e94d87712f04`](https://github.com/Xerxes-2/clewdr/commit/14824f4eae60cedb76f06ee8a235e94d87712f04),
an AGPL-3.0 protocol reference. [License](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/LICENSE).

- Host, session selection and web headers. [Host](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/config/constants.rs#L13-L30), [bootstrap](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/claude_web_state/bootstrap.rs#L35-L164), [headers](https://github.com/Xerxes-2/clewdr/blob/14824f4eae60cedb76f06ee8a235e94d87712f04/src/claude_web_state/mod.rs#L85-L112).

Run `cargo test --locked --test claude_web_auth -- --include-ignored` for session
import contracts using disposable state and synthetic loopback responses.
