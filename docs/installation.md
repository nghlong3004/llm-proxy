# Installation

**Keep the unauthenticated listener on loopback.** Use one server per state directory.

```sh
git clone https://github.com/nghlong3004/llm-proxy.git
cd llm-proxy
```

## Configuration examples

Choose models your account supports. The client examples include personal settings.
Merge only the proxy connection and model settings you need. The Codex example
disables sandboxing and approval prompts. The Claude example skips the dangerous
mode confirmation and includes custom permission rules.

| Example | Destination |
| --- | --- |
| [Proxy](config/.local/state/llm-proxy/config.toml.example) | `<state-dir>/config.toml`, usually `~/.local/state/llm-proxy/config.toml` |
| [Codex CLI](config/.codex/config.toml.example) | `$CODEX_HOME/config.toml` or `~/.codex/config.toml` |
| [Claude Code](config/.claude/settings.json.example) | `~/.claude/settings.json` |

Use the same [state directory](reference/configuration.md#state-directory) for login
and serving. See [editing a running proxy](#editing-a-running-proxy) for config changes.

## Native Ubuntu / WSL

Install Git, [Rust 1.100.0](https://rustup.rs/) and the build dependencies.
From the checkout, run

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config cmake curl ca-certificates
cargo install --path . --locked --root "$HOME/.local" --bin llm-proxy
export PATH="$HOME/.local/bin:$PATH"
state_dir="${LLM_PROXY_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/llm-proxy}"
install -d -m 700 "$state_dir"
test -e "$state_dir/config.toml" || install -m 600 \
  docs/config/.local/state/llm-proxy/config.toml.example "$state_dir/config.toml"
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve
```

Follow the device login prompt. Keep the terminal open while serving.

### Optional systemd user service

Stop the foreground process first. The [unit](../packaging/systemd/llm-proxy.service)
runs `llm-proxy serve` with the same routing configuration as the foreground command.
For a custom state directory, set `LLM_PROXY_STATE_DIR` in a systemd drop-in.

```sh
install -D -m 644 packaging/systemd/llm-proxy.service "$HOME/.config/systemd/user/llm-proxy.service"
systemctl --user daemon-reload
systemctl --user enable --now llm-proxy
journalctl --user -u llm-proxy -f
```

To update an existing unit, repeat the install and daemon-reload steps, then
run `systemctl --user restart llm-proxy`.

## Docker Compose

[Compose](../compose.yaml) uses Linux host networking on `127.0.0.1`.
Its listener flags override TOML. Set `LLM_PROXY_PORT` in the checkout's `.env`
to change the port from 18765.

```sh
docker compose up -d --build
docker compose exec proxy llm-proxy accounts add codex --name personal --login-method device-code
docker compose logs --tail 20 proxy
```

The named volume stores accounts and config in `/var/lib/llm-proxy/state`
as UID/GID 10001. **`docker compose down -v` deletes this state.**
Use the [Docker config editor](#docker) to apply the sample aliases before
using Claude Code or the sample Codex model.

## Editing a running proxy

The [sample aliases](config/.local/state/llm-proxy/config.toml.example) route both
`opus` and `fable` to `gpt-6.3-astra`. Restart after changing the
[proxy TOML](reference/configuration.md#model-routing). Account changes apply immediately.

### Native

For systemd with the default state directory, run

```sh
nano ~/.local/state/llm-proxy/config.toml
systemctl --user restart llm-proxy
systemctl --user is-active llm-proxy
journalctl --user -u llm-proxy -n 20
```

For a foreground server, press Ctrl+C and rerun `llm-proxy serve` with the same flags.

### Docker

From the checkout, use the [config editor](../scripts/edit-docker-config.sh).
It opens a private copy of the volume's config, starting with the example
on first use. Changes go back to the same volume and restart the proxy.

```sh
EDITOR=nano ./scripts/edit-docker-config.sh
docker compose logs --tail 20 proxy
```

## Verify

Run `curl --fail http://127.0.0.1:18765/health` with the configured host port.
Check `ready` for local account eligibility and `/v1/models` for registered IDs.
Test access from [Claude Code](inbounds/claude-code.md) or [Codex CLI](inbounds/codex-cli.md).

## Updating and rollback

When upgrading from a version with a default model, remove `--default-model`
from startup commands and update any [installed unit](#optional-systemd-user-service).
Remove `LLM_PROXY_MODEL` from Compose settings. The proxy warns and ignores an
old `default_model` key in TOML. Replace it with explicit
[aliases](reference/configuration.md#model-routing) for each Claude family you use.
Register custom model IDs in `[models]` if they are no longer alias targets.

1. Record `git rev-parse HEAD`, stop all state users and back up state privately.
   Preserve ownership and permissions (directories 0700, files 0600).
2. From a clean checkout run `git pull --ff-only`.
3. For Docker, rerun `docker compose up -d --build` with the same project and volume.
   For native installs, update the binary and start the service or foreground process.

   ```sh
   cargo build --release --locked
   install -m 755 target/release/llm-proxy "$HOME/.local/bin/llm-proxy"
   systemctl --user restart llm-proxy  # systemd only
   ```

4. Check `/health` and [account status](reference/cli.md#inspect-status).
   To roll back, stop the proxy, verify state compatibility and rebuild the recorded commit.
