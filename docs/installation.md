# Installation

**Keep the unauthenticated listener on loopback.** Run one server per state directory.

```sh
git clone https://github.com/nghlong3004/llm-proxy.git
cd llm-proxy
```

## Configuration examples

| Example | Destination |
| --- | --- |
| [Proxy](config/.local/state/llm-proxy/config.toml.example) | [`<state-dir>/config.toml`](reference/configuration.md#state-directory) |
| [Codex CLI](config/.codex/config.toml.example) | `$CODEX_HOME/config.toml` or `~/.codex/config.toml` |
| [Claude Code](config/.claude/settings.json.example) | `~/.claude/settings.json` |

Merge only the connection and model settings you need. The Codex example disables
sandboxing and approvals. The Claude example skips the dangerous mode confirmation.

## Native Ubuntu / WSL

Install [Rust 1.100.0](https://rustup.rs/). Use the same state directory for login and serving.

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config cmake curl ca-certificates
export PATH="$HOME/.local/bin:$PATH"
cargo +1.100.0 install --path . --locked --root "$HOME/.local" --bin llm-proxy
state_dir="${LLM_PROXY_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/llm-proxy}"
install -d -m 700 "$state_dir"
test -e "$state_dir/config.toml" || install -m 600 \
  docs/config/.local/state/llm-proxy/config.toml.example "$state_dir/config.toml"
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve
```

### Optional systemd user service

Stop the foreground server first. For custom state, set `LLM_PROXY_STATE_DIR` in a user drop-in.

```sh
install -D -m 644 packaging/systemd/llm-proxy.service "$HOME/.config/systemd/user/llm-proxy.service"
systemctl --user daemon-reload
systemctl --user enable --now llm-proxy
```

## Docker Compose

[Compose](../compose.yaml) uses Linux host networking. Set `LLM_PROXY_PORT` in
`.env` to override port 18765. Compose listener flags take precedence over TOML.

```sh
docker compose up -d --build
docker compose exec proxy llm-proxy accounts add codex --name personal --login-method device-code
```

For Claude Code, [set up aliases](#docker). The volume holds
accounts and config in `/var/lib/llm-proxy/state` (UID/GID 10001).
**`docker compose down -v` deletes both.**

## Verify

Run `curl --fail http://127.0.0.1:18765/health` using your port. Check `ready`
for local account eligibility and `/v1/models` for registered models and aliases.

## Updating and rollback

### Publish main and update the local user service

For maintainers with push access and the native service already running, use
[deploy-local.sh](../scripts/deploy-local.sh) from `main`. Pass the files to
commit or stage them first and supply just the message. The checkout must match
the staged changes. The script uses Bash, curl and Python 3. Set `LLM_PROXY_PORT`
if the service listens on a different port.

```sh
./scripts/deploy-local.sh "fix: adjust model routing" src/application/request_routing.rs
```

The script runs the local checks and release build, commits, pushes to
`origin/main`, replaces `~/.local/bin/llm-proxy` and restarts the systemd user
service. It verifies the running executable and `/health`. Account readiness is
reported separately. If restart or health verification fails, the script restores
the previous binary and restarts it. The pushed commit stays on the remote.
Run `./scripts/deploy-local.sh` without arguments on clean `main` to retry.

### Editing a running proxy

Pulling changes leaves your active `config.toml` intact. To route Opus, for example,
set `opus = "gpt-6.3-astra"` under [`[providers.codex.models]`](reference/configuration.md#model-routing).

#### Native

Run `nano ~/.local/state/llm-proxy/config.toml` or use your custom
[state directory](reference/configuration.md#state-directory). Restart after saving.

- **systemd** — Run `systemctl --user restart llm-proxy`.
- **Foreground** — Press Ctrl+C and rerun `llm-proxy serve` with the same flags.

#### Docker

From the checkout, run the [editor](../scripts/edit-docker-config.sh) for the same
Compose project. It loads the volume's config or the example on first use, then
restarts the proxy if the file changed.

```sh
EDITOR=nano ./scripts/edit-docker-config.sh
docker compose logs --tail 20 proxy
```

### Upgrading the proxy

1. Record `git rev-parse HEAD`, stop all state users and back up state privately.
   Preserve ownership and modes (directories 0700, files 0600).
2. Run `git pull --ff-only` from a clean checkout.
3. Remove legacy `--default-model` and `LLM_PROXY_MODEL` settings. Reinstall
   any affected [unit](#optional-systemd-user-service).
4. Before starting the new binary, migrate [config.toml](#editing-a-running-proxy).
   Move each alias into `[providers.<id>.models]` and remove the old top-level
   aliases, models and profiles tables. Register direct IDs by mapping them
   to themselves. Move custom search mappings to `[providers.codex.search_models]`.
   Remove default_model, wire_api and model limits from the proxy config.
   Use default_provider, listen_port and [nested Codex endpoints](reference/configuration.md#codex-endpoints).
   Old configuration keys cause a startup error. No files are migrated automatically.
5. Rebuild and start the proxy.
   - **Native** — Repeat the [install command](#native-ubuntu--wsl) and restart the server.
   - **Docker** — Run `docker compose up -d --build` with the same project and volume.
6. Check [health](#verify) and [account status](reference/cli.md#inspect-status).

To roll back, stop the proxy, check state compatibility and restore its matching configuration and rebuild the recorded commit.
