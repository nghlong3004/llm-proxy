# Antigravity

## Sign in and route a model

```sh
llm-proxy accounts add agy --name google-personal
llm-proxy status agy
```

Browser OAuth uses PKCE and a state-checked callback at
`http://localhost:51121/oauth-callback`. Use the same state directory for login and
serving. With Linux host-network Compose, prefix the sign-in command with
`docker compose exec proxy` and open the printed URL in the Docker host's browser.
AGY uses browser OAuth. [Installation guide](installation.md)

The proxy obtains OAuth client configuration on demand. [Client source and overrides](#provenance)

Register an account-supported model with `provider = "agy"` in its model policy.
Canonical IDs may differ from first-party API IDs. [Model routing](configuration.md#mixed-providers)

## Current limits and operational notes

| Supported | Scope |
| --- | --- |
| Text and base64 images | Claude and Gemini routes |
| Function tools and results | Claude routes. Richer object-root schemas use `parametersJsonSchema` in place of `parameters`. Service acceptance is unverified live. |
| Reasoning | Omit `output_config.effort` and `reasoning_effort`. Every explicit value, including `medium` and `none`, returns `unsupported_reasoning_effort` before account selection. Omission keeps the configured Claude `-thinking` budget. |
| Account telemetry | Cached status only. Live usage and banked resets are unsupported. |

Gemini function tools, hosted search, compaction, forced tool choice and structured
output are unsupported. Send action-review requests to a supporting provider.
Output and thinking caps are local policy. Token counting uses a local estimate
independent of generation checks. [Claude Code action review](configuration.md#action-review--auto-mode-routing) ·
[Function schema reference](https://aistudio.google.com/api-reference/caching)

## Integration policy

- The adapter uses the daily Cloud Code Assist endpoint and
  `v1internal:streamGenerateContent?alt=sse` for both downstream response modes.
- A stable authenticated user ID and managed project identify the account. Login
  requires a usable project before publishing credentials. Refresh uses the shared
  generation-checked refresh lifecycle. [Account lifecycle](architecture.md#account-lifecycle)
- Caller prompts are preserved. The adapter omits upstream prompt impersonation
  and signature bypasses. It replays thought signatures only with verified proxy
  provenance for the same account, login generation and canonical model.
- Generic 429, `RESOURCE_EXHAUSTED`, retry hints and model capacity do not establish
  account-wide exhaustion. Unsupported controls fail before dispatch. [Request lifecycle](architecture.md#request-lifecycle)

## Provenance

The Rust integration follows MIT protocol material from
`badrisnarayanan/antigravity-claude-proxy` at `7c672fdc6fa62fcd50e8f75df5644dad6a63c2dc`
(2026-11-07, copyright 2024 Badri Narayanan S). Its `src/constants.js` credits
`NoeFabris/opencode-antigravity-auth`. [Pinned reference](https://github.com/badrisnarayanan/antigravity-claude-proxy/tree/7c672fdc6fa62fcd50e8f75df5644dad6a63c2dc) · [MIT attribution](../LICENSE)

| Source paths at that revision | Contract |
| --- | --- |
| `src/constants.js`, `src/auth/oauth.js` | OAuth client configuration, token/userinfo and PKCE |
| `src/account-manager/{credentials,onboarding}.js` | Managed project discovery and onboarding |
| `src/cloudcode/request-builder.js`, `src/format/content-converter.js` | Cloud Code request wrapper and native parts/tools |
| `src/cloudcode/sse-streamer.js`, `src/format/response-converter.js` | SSE candidate parts, thought signatures, usage and finish metadata |
| `src/cloudcode/{rate-limit-parser,model-api}.js` | Ambiguous capacity/rate errors and canonical IDs |

On first uncached AGY login or refresh, the proxy reads `src/constants.js` from
the pinned `raw.githubusercontent.com` URL. It checks SHA-256
`abebb46f041f9daa26bba4d855626946bad33edd369da1dbfe1bad4d0bb9b7d8` before extracting
only the two `OAUTH_CONFIG.clientId/clientSecret` strings. JavaScript is treated as
data. Source-provided endpoints, prompts and other configuration are ignored.

The verified bytes are cached atomically at
`<state-dir>/agy-oauth-client/7c672fdc6fa62fcd50e8f75df5644dad6a63c2dc/reference.txt`.
Cache reads recheck the digest and fail on corruption. Directories are `0700`, files
are `0600`, and the cache contains reference bytes only. The pin excludes redirects
and branch-head updates. Construction, offline status and Codex-only startup can
run without downloading the file. Synthetic endpoint injection uses explicit client
configuration.

Set both `LLM_PROXY_AGY_CLIENT_ID` and `LLM_PROXY_AGY_CLIENT_SECRET` for an override
in the process environment. Use the same pair for login and serving. Partial, empty
and malformed overrides fail. Provider acceptance and account entitlement are separate
from the source pin.

## Login project protocol

Project discovery and onboarding also follow `NoeFabris/opencode-antigravity-auth`
at `821f824440b2b7c9ffe96bbdfad9d5cdead2f1de` (MIT, copyright 2025 Jens).
[Discovery](https://github.com/NoeFabris/opencode-antigravity-auth/blob/821f824440b2b7c9ffe96bbdfad9d5cdead2f1de/src/antigravity/oauth.ts) · [Onboarding](https://github.com/NoeFabris/opencode-antigravity-auth/blob/821f824440b2b7c9ffe96bbdfad9d5cdead2f1de/src/plugin/project.ts) · [Constants](https://github.com/NoeFabris/opencode-antigravity-auth/blob/821f824440b2b7c9ffe96bbdfad9d5cdead2f1de/src/constants.ts) · [MIT attribution](../LICENSE)

Compared with baseline `7c652b2cbd2a74557faa238648ef1df0c4219e21`, login uses the daily
Cloud Code endpoint, string metadata and `tier_id`. Both JSON requests use Bearer
authorization at `https://daily-cloudcode-pa.googleapis.com`.

| POST path | JSON body | Timeout |
| --- | --- | --- |
| `/v1internal:loadCodeAssist` | `{"metadata":{"ideType":"ANTIGRAVITY"}}` | 10 seconds |
| `/v1internal:onboardUser` | `{"tier_id":"<selected-tier>","metadata":{"ide_type":"ANTIGRAVITY","ide_version":"2.24.0","ide_name":"antigravity"}}` | 30 seconds |

Discovery pins the reference User-Agent
`antigravity/hub/2.24.0 (aidev_client; os_type=darwin; arch=arm64; cl=1000335682)`.
Onboarding appends ` google-api-nodejs-client/10.3.0` and adds `Accept: */*` and
`X-Goog-Api-Client: gl-node/22.21.1`. Token/userinfo headers retain the separate OAuth
flow. The version, platform and changelist are fixed wire values.

Tier priority is usable default allowed tier → usable first allowed entry →
`currentTier.id` → `free-tier`. IDs must be trimmed nonempty strings. A project can
be a string or an object with a usable `id`.

Explicit login can send at most ten onboarding POSTs, five seconds apart, while
successful responses report pending (`done` false or absent). HTTP, provider,
malformed response and transport/read errors stop the operation. `done: true`
without a project triggers up to three read-only discovery checks, immediately
and then five seconds apart. Discovery errors stop those checks. Inference and
refresh never run project discovery or onboarding.

CLI diagnostics contain operation, host, HTTP status, tier class, `done` and field
presence/type. `free-tier` and `standard-tier` are the only literal tier values.
Share these sanitized diagnostics when reporting login trouble.

Synthetic localhost tests cover the wire contract, pending bounds and credential
publication. Authenticated provisioning and service acceptance are unverified.
