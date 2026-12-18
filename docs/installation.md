# Installation

**Keep the unauthenticated listener on loopback.** Use one server per state directory.

```sh
git clone https://github.com/nghlong3004/llm-proxy.git
cd llm-proxy
```

## Configuration examples

Merge the examples with existing settings. Choose models your account supports.

| Example | Destination |
| --- | --- |
| [Proxy](config/.local/state/llm-proxy/config.toml.example) | `<state-dir>/config.toml`, usually `~/.local/state/llm-proxy/config.toml` |
| [Codex CLI](config/.codex/config.toml.example) | `$CODEX_HOME/config.toml` or `~/.codex/config.toml` |
| [Claude Code](config/.claude/settings.json.example) | `~/.claude/settings.json` |

Use the same [state directory](reference/configuration.md#state-directory) for login
and serving. Restart after changing proxy TOML. Account changes apply immediately.

## Native Ubuntu / WSL

Install Git, [Rust 1.100.0](https://rustup.rs/) and the build dependencies.
From the checkout, run

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config cmake curl ca-certificates
cargo install --path . --locked --root "$HOME/.local" --bin llm-proxy
export PATH="$HOME/.local/bin:$PATH"
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve
```

Follow the device login prompt. Keep the terminal open while serving.

### Optional systemd user service

Stop the foreground process first. The [unit](../packaging/systemd/llm-proxy.service)
sets `--default-model gpt-6.1-sol`, overriding TOML. Set any custom model and
`LLM_PROXY_STATE_DIR` in the unit or a drop-in.

```sh
install -D -m 644 packaging/systemd/llm-proxy.service "$HOME/.config/systemd/user/llm-proxy.service"
systemctl --user daemon-reload
systemctl --user enable --now llm-proxy
journalctl --user -u llm-proxy -f
```

## Docker Compose

[Compose](../compose.yaml) uses Linux host networking on `127.0.0.1`.
Its flags override TOML. Set `LLM_PROXY_PORT` (18765) and `LLM_PROXY_MODEL`
(gpt-6.1-sol) in the checkout's `.env` to change them.

```sh
docker compose up -d --build
docker compose exec proxy llm-proxy accounts add codex --name personal --login-method device-code
docker compose logs -f proxy
```

The named volume stores accounts and config in `/var/lib/llm-proxy/state`
as UID/GID 10001. **`docker compose down -v` deletes this state.**

## Verify

Run `curl --fail http://127.0.0.1:18765/health` with the configured host port.
Check `ready` for local account eligibility and `/v1/models` for registered IDs.
Test access from [Claude Code](inbounds/claude-code.md) or [Codex CLI](inbounds/codex-cli.md).

## Updating and rollback

1. Record `git rev-parse HEAD`, stop all state users and back up state privately.
   Preserve ownership and permissions (directories 0700, files 0600).
2. From a clean checkout run `git pull --ff-only`.
3. For native installs, repeat `cargo install` above with `--force` and restart
   the process. For Docker, rerun `docker compose up -d --build` with the same project and volume.
4. Check `/health` and [account status](reference/cli.md#inspect-status).
   To roll back, stop the proxy, verify state compatibility and rebuild the recorded commit.
