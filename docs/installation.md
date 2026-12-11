# Installation and updates

Choose **native Ubuntu/WSL** or **Docker Compose**. Commands below are for you to
run deliberately; login contacts the provider and stores private OAuth credentials.
No provider login or inference is needed merely to build the proxy.

## Configuration examples

Review and merge these files into your existing settings rather than overwriting
unrelated configuration. The examples use loopback port `18765` and contain no
account credentials.

| Component | Example | Where it goes |
| --- | --- | --- |
| Proxy | [config.toml.example](config/.local/state/llm-proxy/config.toml.example) | `<state-dir>/config.toml`, normally `~/.local/state/llm-proxy/config.toml` |
| Codex CLI | [config.toml.example](config/.codex/config.toml.example) | `$CODEX_HOME/config.toml` or `~/.codex/config.toml` |
| Claude Code | [settings.json.example](config/.claude/settings.json.example) | `~/.claude/settings.json` |

The Codex CLI example selects `gpt-6.2-sol` and requests live hosted web search.
Merge its matching model policy into the proxy if your upstream supports it;
set `web_search = "disabled"` in the client to start without hosted search. Use
`/v1` in the Codex CLI base URL, but not in the Claude Code base URL.

## Get the source

Install Git first (`sudo apt-get install -y git` on Ubuntu), then:

```sh
git clone https://github.com/nghlong3004/llm-proxy.git
cd llm-proxy
```

## Native Ubuntu / WSL

### Build and install

In Ubuntu/WSL, install prerequisites and Rust **1.100.0** (review the installer first):

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config cmake curl ca-certificates
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.100.0
. "$HOME/.cargo/env"
cargo install --path . --locked --root "$HOME/.local" --bin llm-proxy
export PATH="$HOME/.local/bin:$PATH"
```

This builds from source and installs `~/.local/bin/llm-proxy`. Add the PATH export
to `~/.bashrc` or `~/.zshrc` for new terminals. See [updating](#updating-and-rollback)
for an existing installation.

### Sign in, then run in the foreground

Choose a [Codex sign-in method](reference/cli.md#add-or-renew). Sign-in and serving
must use the same state directory. State path precedence is `--state-dir PATH`,
`LLM_PROXY_STATE_DIR`, `$XDG_STATE_HOME/llm-proxy` when nonempty, then
`$HOME/.local/state/llm-proxy`. [State and option precedence](reference/configuration.md)

Merge the [proxy example](#configuration-examples) into `<state-dir>/config.toml`
and choose a `default_model` your account can access. Then run:

```sh
llm-proxy serve
```

Keep the terminal open; Ctrl+C stops the process. The default listener is
`127.0.0.1:18765` and has no client authentication. CLI flags override TOML;
restart to reload TOML. Account changes do not require restart. See the
[CLI flags](reference/cli.md#server-and-live-routing) and [configuration examples](#configuration-examples).

### Optional systemd user service

Use this instead of the foreground process, not alongside it on the same port.
WSL must have systemd enabled and a working user manager; otherwise use foreground mode.

```sh
install -D -m 644 packaging/systemd/llm-proxy.service "$HOME/.config/systemd/user/llm-proxy.service"
systemctl --user daemon-reload
systemctl --user enable --now llm-proxy
```

The supplied unit runs `%h/.local/bin/llm-proxy serve --default-model gpt-6.1-sol`.
That fixed model overrides `config.toml`; adjust the unit or an `ExecStart` override
if necessary (a drop-in must first clear `ExecStart=`). A user service does not
inherit your terminal's environment. If login used a custom state path or
`XDG_STATE_HOME`, explicitly align the unit's `LLM_PROXY_STATE_DIR` with that path
before starting it, for example through `systemctl --user edit llm-proxy`.
After unit changes, run `systemctl --user daemon-reload` and
`systemctl --user restart llm-proxy`.

```sh
systemctl --user status llm-proxy
journalctl --user -u llm-proxy -f
systemctl --user stop llm-proxy
```

## Docker Compose

Use Docker Engine and the Docker Compose plugin on Linux. Compose builds the
image from the source checkout and uses host networking. The proxy listens
directly on the host's IPv4 loopback address. [Docker host networking](https://docs.docker.com/engine/network/drivers/host/)

The default host port is `127.0.0.1:18765`. If it is occupied, set
`LLM_PROXY_PORT=18766` in the checkout's local `.env` before starting Compose.
Keep the same value for later updates and use that host port in the client.
`LLM_PROXY_MODEL` overrides the Compose model `gpt-6.1-sol`. For example, set
`LLM_PROXY_MODEL=gpt-5.5` in the same `.env` for a full-mode default. These
variables interpolate Compose flags; they do not configure a native process.

```sh
docker compose up -d --build
docker compose exec proxy llm-proxy accounts add codex --name personal --login-method device-code
```

Open the printed URL in your host browser and enter the device code. This login
stores credentials in the container's persistent state, not your native state.
The image runs as UID/GID **10001:10001**. Compose mounts the named `state` volume
at `/var/lib/llm-proxy`; its private `state/` child is initialized by image copy-up
and used through `LLM_PROXY_STATE_DIR=/var/lib/llm-proxy/state`. Directories are
`0700`, credential files `0600`. Keep this ownership/permissions if restoring or
changing storage; a host bind mount does not receive the image's copy-up setup.

### Connect a client on the host

Use `http://127.0.0.1:18765` or the port set in `LLM_PROXY_PORT`. The API binds
only to `127.0.0.1` and accepts requests directly on that socket. Requests from
the proxy to providers follow the host's routing and VPN policy.
Configure [Claude Code](inbounds/claude-code.md) with the root URL or
[Codex CLI](inbounds/codex-cli.md) with the `/v1` base URL.

### Manage the Compose deployment

```sh
docker compose logs -f proxy  # follow logs; Ctrl+C only exits log following
docker compose stop          # stop containers, keep state
docker compose start         # start existing stopped containers
docker compose down          # remove containers, keep named volume
```

**Do not use `docker compose down -v`: it deletes the state volume, including
accounts and credentials.** Keep the same Compose project/volume when updating.

## Verify without contacting a provider

Check health from the host with the configured port.

```sh
curl --fail http://127.0.0.1:18765/health
```

For cached account status, run `llm-proxy accounts status` on a native installation or
`docker compose exec proxy llm-proxy accounts status` for Docker.

Health `status: "ok"` means the HTTP process is healthy, **not** necessarily ready.
Inspect `ready` and account counts; readiness reflects local eligibility, not a
successful provider request or model entitlement. `accounts status` reads cached
metadata offline; do not add `--refresh` unless you intend an authenticated request.

## Updating and rollback

An update does not require signing in again. Keep the same state directory,
service options and Compose project/volume. Do not run login or authenticated
tests merely to verify an update.

### Prepare and back up

1. Check `git status --short` and `git branch --show-current`; preserve local
   changes and use the intended tracked branch. Record `git rev-parse HEAD`
   for rollback, then review incoming configuration and packaging changes.
2. Stop the proxy and all other state users (login, refresh and reset commands).
   Use Ctrl+C for foreground mode, `systemctl --user stop llm-proxy` for systemd,
   or `docker compose stop` for Docker, and wait for exit.
3. Back up the entire state directory/volume and customized service files outside
   Git. Backups contain credentials: keep directories `0700`, files `0600`, and
   preserve ownership (Docker: `10001:10001`). Do not inspect or publish secrets.

With a clean checkout on the intended branch:

```sh
git pull --ff-only
git rev-parse HEAD
```

If fast-forward fails, reconcile deliberately; do not discard work with
`git reset --hard`.

### Rebuild and restart

For native installations with Rust 1.100.0:

```sh
cargo install --path . --locked --force --root "$HOME/.local" --bin llm-proxy
```

This installs the binary actually used by the supplied systemd service.
`cargo build --release --locked` alone only updates `target/release/llm-proxy`;
it neither installs that binary nor replaces a running process. After a successful
install, restart foreground mode with the same flags, or use:

```sh
systemctl --user restart llm-proxy
systemctl --user status llm-proxy
```

If the unit or drop-ins changed, reconcile them without overwriting customizations
and run `systemctl --user daemon-reload` before restarting. Preserve the intended
model and state path; the supplied unit's model flag overrides TOML.

For Docker, retain the same `.env`, project name and named volume:

```sh
docker compose up -d --build
```

Do not use `down -v`. After any restart, run `llm-proxy use codex` with the same
state directory if you use live model mappings (prefix with
`docker compose exec proxy` for Docker).

### Verify and roll back

Check the installed binary's `--version`, offline `accounts status` and
[`/health`](#verify-without-contacting-a-provider) using the actual port. On Linux
with systemd, check the running executable rather than just the installed file:

```sh
pid=$(systemctl --user show llm-proxy.service -p MainPID --value)
"/proc/$pid/exe" --version
```

A version string alone does not identify a commit when multiple builds share a
version. Confirm the source commit, successful installation and process restart.
No offline check proves upstream access.

To roll back, stop all state users, save current state privately, and use
`git switch --detach PREVIOUS_COMMIT` from a clean checkout. Rebuild and restart
with the same state only after checking compatibility: older binaries may not
read newer state. Restoring a backup can lose account changes or revive stale
credentials. Return to the intended tracked branch before the next pull.

Next: [client setup](inbounds/claude-code.md), [Codex CLI](inbounds/codex-cli.md),
[configuration](reference/configuration.md) and [account commands](reference/cli.md#accounts).
