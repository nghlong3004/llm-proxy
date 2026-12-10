# Codex

For Codex CLI as a **client** of the proxy, see [OpenAI Responses](responses.md).

The native `codex` adapter routes Anthropic Messages requests to the Codex Responses
backend with the selected ChatGPT subscription account.

## Sign in

Use browser OAuth with `llm-proxy accounts add codex --name work`. Add
`--login-method device-code` for device-code sign-in, including Docker. Use the same
state directory as the running proxy. [Installation and sign-in](installation.md)

## Model and execution options

Set `default_provider = "codex"` with a `default_model` your account can access,
or set `provider = "codex"` for an individual model. Use `llm-proxy use codex` to
switch a running proxy. [Routing and live switching](configuration.md#model-routing)

GPT-5.6 and GPT-6 model families default to Responses Lite unless their model
policy overrides it. Set `responses_lite = false` to use the full lane, which
allows parallel tools when the request, model and account support them. The
`-fast` and `-ultrafast` suffixes request the `priority` and `ultrafast` service
tiers. Native hosted search uses the full search lane and accepts a `search_model`
override.

```toml
[models."gpt-6.1-sol"]
responses_lite = false
# search_model = "another-account-supported-search-model"
```

Codex supports streaming and buffered responses, supported function tools and
structured output. Omitted reasoning effort defaults to `medium`. Token counting
is a local estimate. Codex can handle the structured classifier request from Claude
Code. [Action-review routing](configuration.md#action-review--auto-mode-routing)

## Usage and quota resets

`llm-proxy status codex` reads cached usage. Add `--refresh` for a live read of
reported quota windows, prepaid credits and banked resets. Each quota window
has its own reset countdown. If the account offers banked resets, use the shared
reset workflow for preview, confirmation and retry. [Quota reset commands](configuration.md#quota-reset-and-uncertain-outcomes)

`codex_endpoint` defaults to `https://chatgpt.com/backend-api/codex/responses`.
`codex_account_endpoint` defaults to `https://chatgpt.com/backend-api` and serves
usage and reset requests independently of inference.

## Provenance and checks

Request/header fixtures and the ported schema rules follow the MIT-licensed
`raine/claude-code-proxy` revision `fe107180f7a69c6d63dd4421a6567cf641c1f103`.
[Fixture contract and regeneration](../tests/fixtures/codex/README.md) · [MIT attribution](../LICENSE)

The usage and reset wire fields follow `openai/codex` revision
`ee344ca9458351a6ea102795fa73110ad3ede5dc` in `backend-client/src/types.rs`
and `backend-client/src/client/rate_limit_resets.rs`. [Account usage adapter](../src/adapters/outbound/codex/account_usage.rs)

Run `cargo test --locked --test codex_account_usage --test http_contract -- --include-ignored`
for synthetic localhost coverage of usage, quota reset and inference contracts.
