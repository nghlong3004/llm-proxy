# Tool-output compaction

The proxy can shorten recognized tool-result text in **Anthropic Messages**
requests before inference and before the local `/v1/messages/count_tokens`
estimate. The estimate is not an upstream billing count. The proxy does not
run commands, rewrite their arguments, or save the original output for
retrieval. The tool call, result ID, and message structure stay intact.
**Native `/v1/responses` transcripts are never compacted.**

## Enable the proxy filter

```toml
[tool_result_compaction]
enabled = true
previews = false
```

Both flags default to `false`. `previews = true` has no effect unless
`enabled = true`. Restart after editing [proxy configuration](configuration.md).
Changing these settings between turns can alter the prompt-cache prefix.

The filter matches an earlier assistant tool call to a later user result by
an unambiguous ID. It considers a single plain-text result from `Bash`, or from
a path-only `Read` when previews are enabled. Shell syntax outside the narrow
command parser (including pipes, compound commands, quoted arguments, and
expansions), structured results, known truncation markers, signed reasoning
history, and action reviews pass through unchanged. Unknown or custom output
passes through as well: matching a command name alone is not enough.
Successful replacements begin with `[tool output compacted]` and must be shorter
than the original, including the marker.

Fixed filter bounds (not settings): at most 4,096 messages and 4,096 top-level
content blocks, with 512 KiB of candidate result text scanned per request. A
result must be 128 bytes through 64 KiB and at most 2,048 lines. Matched IDs are
limited to 256 bytes, command text and `Read` paths to 1,024 bytes, and `Bash`
command words to 64. Limits apply to filtering, not to what a tool may return.

## Recognized profiles

| Family | Supported commands and output formats |
| --- | --- |
| Tests | Plain-text `cargo test` and `cargo nextest run`; quiet pytest progress (`pytest` or `python -m pytest`, including `python3`); verbose Go test RUN/PASS pairs; Jest suite rows; `vitest run`; Playwright list reporter; Bun/Deno test; Gradle `test`, `test…UnitTest`, and `connected…AndroidTest`; Maven Surefire `test` and matching Failsafe `integration-test`; sbt ScalaTest/MUnit test output. Only known progress is removed; tool results marked as errors are unchanged for runners other than Cargo, nextest, and pytest. |
| Package scripts | Exactly `npm test` or `pnpm test` with a recognized package-script banner for `jest`, `jest --runInBand`, `vitest run`, or `playwright test --reporter=list`. Unknown scripts and other reporter modes are unchanged. |
| Build and package | Cargo `build`, `check`, `clippy` with recognized flags, or `install CRATE`; Gradle `build` (also `--console=plain`); Maven `install`; `pnpm install` with the recognized single-project progress format; `next build`, `ng build`, `basedpyright --verbose`, `pre-commit run` (also `--all-files`), and `quarto render FILE.qmd`. |
| Git | English `git status`; `git log --format=medium`; `git show --no-patch --format=medium`; `git ls-tree -r --name-only REF`; completed object progress for exact `git push --progress`, `git pull --progress`, or `git fetch --progress` tool calls. |
| Search and listings | `rg --no-config --heading --line-number --color=never PATTERN ROOT`, `rg --no-config --with-filename --line-number --color=never PATTERN ROOT`, `grep -rnH PATTERN ROOT`, `find ROOT -type f`, `tree --charset=UTF-8`, `ls -l --time-style=long-iso --color=never --quoting-style=escape`, `wc FILE`, `wc -l FILE`, and `df -lP`. |
| Local Docker | With `docker --host unix:///var/run/docker.sock`, recognized native ASCII tables from `ps`, `images`, and `compose ps` are reprinted with tabs without dropping columns. `logs --timestamps NAME` folds only adjacent identical timestamped `INFO` records. Custom formats and implicit contexts are unchanged. |
| Optional previews | One Markdown `.md` file via `cat` or native `Read` (path only, recognized line numbering), preserving the first and last eight lines and marking omissions; complete one-file/one-hunk human display from `git diff --color=always`, which can shorten runs of context lines without dropping actual changes. Plain patches, `head`/`tail`, and JSON are unchanged. |

Path listings group consecutive paths by directory: `src/ a.rs b.rs`, for
example, denotes `src/a.rs` and `src/b.rs`. Short, truncated, or ambiguous output
remains unchanged, as does any result that would not get shorter under the
applicable filter.

Do not rely on compaction for `sbt testOnly` in Bash request text, other runner
or reporter variants, Go build/vet, Go/JS/Python lint and package outputs not
listed above, other Gradle/Maven/sbt build goals, Spring Boot, Make, Just, Task,
Mise, other Git branch/stash/worktree or `jj`/`yadm`/`gt` formats, AST search,
`du`, `stat`, `ps`, `systemctl`, other Docker table layouts and Compose
logs/build, local SQL, loopback network clients, or dependency/environment
reports. Plain patches, machine-consumed JSON, and already-selected
`head`/`tail` ranges stay intact by design.

## Explicit local output wrapper

From the repository root:

```text
llm-proxy-wrap [--raw | --previews | --human-porcelain] -- PROGRAM [ARG ...]
```

| Mode | Behavior |
| --- | --- |
| No mode flag | Compact recognized human-readable stdout without optional previews. |
| `--raw` | Forward original stdout/stderr without capture; command scope still applies. |
| `--previews` | Also allow supported previews that explicitly mark omissions. |
| `--human-porcelain` | Format only exact `git status --porcelain=v1` for human display. |

Mode flags are mutually exclusive. `--` is required. Program and arguments must
be UTF-8; use the literal supported program name (`cargo`, not an absolute path).

```sh
cargo install --path . --locked --root "$HOME/.local" --bin llm-proxy-wrap
llm-proxy-wrap -- cargo test --locked
llm-proxy-wrap --raw -- cargo test --locked
llm-proxy-wrap --human-porcelain -- git status --porcelain=v1
```

`llm-proxy-wrap` is a separate client executable, not included in the server
container. It reads no proxy settings. It runs the specified argument vector
once in the caller's working directory with inherited environment and stdin;
it does not invoke a shell automatically. It buffers only eligible stdout and
forwards stderr unchanged. A failed run, unrecognized output, or output over
64 KiB is forwarded from the same run without replay. The wrapper returns the
child's exit code (or `128 + signal` on Unix). Unsupported commands or invalid
syntax return `2`; program not found returns `127`, other launch errors `126`,
and child I/O failures `1`.

Capture can reorder stdout relative to stderr and is skipped if stdin or
stdout is a terminal. Use `--raw` for a supported command when exact stream
bytes and timing matter, and `--previews` only when omissions are acceptable.
`--human-porcelain` requires exactly `git status --porcelain=v1` and never adds
that flag. Without this opt-in, porcelain stays machine-readable.

The wrapper uses the shared profiles where they apply to stdout, but does not
emulate native `Read`, wrap Git `push`/`pull`/`fetch`, or configure reporters to
force compaction. Its command scope still applies in `--raw`: invoke rejected
commands directly instead. The server never invokes this wrapper.

## Provenance

The pure strategies were validated against synthetic fixtures. RTK CLI
references are pinned to [16b02ac8](https://github.com/rtk-ai/rtk/tree/16b02ac8fdd8b8ea6e4b7d178d08854b772b165e).
Adapted portions retain the RTK Apache-2.0 notice in the root
[LICENSE](../../LICENSE). No RTK daemon, engine, subprocess runner, or
retrieval code is included.
