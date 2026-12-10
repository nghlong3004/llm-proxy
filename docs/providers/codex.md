# Codex upstream

Codex is the only inference provider. The proxy sends both Anthropic Messages
and OpenAI Responses requests to the Codex backend using proxy-owned OAuth.
The inbound clients are configured separately: [Claude Code](../inbounds/claude-code.md)
and [Codex CLI](../inbounds/codex-cli.md).

## Sign in

These commands contact Codex and write private credentials. Choose one and use
the **same state directory as the serving process**:

```sh
llm-proxy accounts add codex --name work --login-method browser
# Or, for a headless environment:
llm-proxy accounts add codex --name work --login-method device-code
```

Browser login is the default. It prints a URL and expects the browser to reach
`http://localhost:1455/auth/callback` on the machine running the command. For
Docker, use device code: prefix the command with `docker compose exec proxy`.
If Codex rejects the device flow, check ChatGPT's device-login security setting
or use browser login. Add a different account with a different local name.

Use `llm-proxy accounts status codex` to inspect cached status without contacting
Codex and `llm-proxy accounts use work` to make an eligible account preferred for
new requests. Account selection is persistent. Rename and removal rules, legacy
accounts, and selector syntax are in the [CLI reference](../reference/cli.md#accounts).

## Model and execution options

Set `default_provider = "codex"` with a `default_model` your account can access,
or set `provider = "codex"` for an individual model. Use `llm-proxy use codex` to
activate its configured client-model mappings for new requests.
See [model routing](../reference/configuration.md#model-routing).

GPT-5.6 and GPT-6 model families default to Responses Lite unless their model
policy overrides it. Set `responses_lite = false` to use the full lane, which
allows parallel tools when the request, model and account support them. The
`-fast` and `-ultrafast` suffixes request the `priority` and `ultrafast` service
tiers. The legacy Anthropic hosted WebSearch translation uses the full search lane
and accepts a `search_model` override. Native Responses also requires a full
lane and can forward hosted `web_search` when
[`native_web_search` is enabled](../inbounds/codex-cli.md#hosted-web-search-optional)
on the resolved target.

```toml
[models."gpt-6.1-sol"]
responses_lite = false
# search_model = "another-account-supported-search-model"
```

Codex supports streaming and buffered responses, supported function tools and
structured output. Omitted Anthropic-path reasoning effort defaults to `medium`; the native
Responses path does not inject an effort when omitted. Anthropic token
counting is a local estimate. Codex can handle the structured classifier request from Claude
Code. [Action-review routing](../inbounds/claude-code.md#action-review-and-auto-mode)

## Usage and quota resets

`llm-proxy accounts status codex` reads cached usage. Add `--refresh` for a live
read of reported quota windows, prepaid credits and banked resets. Each window
has its own reset countdown. Prepaid credits and banked resets are different
balances. After resetting outside the proxy, use `accounts status codex --refresh`:
only authoritative `ordinary_usage_allowed=true` clears a matching exhausted
state. It does not clear sign-in status or change the preferred account.

If the account offers banked resets, a preview still contacts Codex. Only `--yes`
requests redemption; a timeout after dispatch may mean the reset was consumed.
For an uncertain outcome, reuse the reported request ID with `--yes --retry`
instead of starting a new reset. The backend may expire idempotency records.
[Reset flags and examples](../reference/cli.md#preview-or-redeem-a-banked-reset)

`codex_endpoint` defaults to `https://chatgpt.com/backend-api/codex/responses`.
`codex_account_endpoint` defaults to `https://chatgpt.com/backend-api` and serves
usage and reset requests independently of inference.

## Provenance and checks

Request/header fixtures and the ported schema rules follow the MIT-licensed
`raine/claude-code-proxy` revision `fe107180f7a69c6d63dd4421a6567cf641c1f103`.
[Fixture contract and regeneration](../../tests/fixtures/codex/README.md) · [MIT attribution](../../LICENSE)

The usage and reset wire fields follow `openai/codex` revision
`ee344ca9458351a6ea102795fa73110ad3ede5dc` in `backend-client/src/types.rs`
and `backend-client/src/client/rate_limit_resets.rs`. [Account usage adapter](../../src/adapters/outbound/codex/account_usage.rs)

Run `cargo test --locked --test codex_account_usage --test http_contract -- --include-ignored`
for synthetic localhost coverage of usage, quota reset and inference contracts.
