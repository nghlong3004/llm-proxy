# Docker reference notes

Inspected on 2026-11-25:

- `raine/claude-code-proxy`, main at
  `436851f940ceb9cfa47972b95e3b7b0115a94d39`.
  `src/config.rs` exposes `CCP_BIND_ADDRESS` / `bindAddress` with a default of
  `127.0.0.1`. Its README and configuration guide keep client gateway settings
  separate from proxy listener configuration. The inspected tree contains no
  Dockerfile or Compose file.
- `kapybara-org/zerosub`, main at
  `b676f545a1aa78b1c92750d45e07611a2fd07c61`.
  The inspected tree contains no Dockerfile or Docker Compose deployment to port.
  Its account/agent runtime is not needed to package this standalone proxy.

Compose uses the Linux host network and runs the same CLI with
`--listen-address 127.0.0.1`. This gives the proxy a direct loopback listener
on the host. The default port is `18765`, configurable through `LLM_PROXY_PORT`.
[Host client setup](installation.md#connect-a-client-on-the-host)

The Docker-specific packaging is maintained here: a Rust 1.100.0 multi-stage
build, Debian runtime without Rust tools, non-root UID/GID 10001, private named
state volume, and SIGINT with a 45-second shutdown grace period. Device-code login
uses the container's separate state volume for credentials.

`scripts/check-docker.py` uses a disposable Compose project, private synthetic
state and random loopback host port. It checks host HTTP access, image user,
permissions, persistence/recreation, hot removal and clean shutdown. It never
uses existing credentials or authenticated upstream inference.

Reference source:
[raine configuration](https://github.com/raine/claude-code-proxy/blob/436851f940ceb9cfa47972b95e3b7b0115a94d39/src/config.rs),
[ZeroSub tree](https://github.com/kapybara-org/zerosub/tree/b676f545a1aa78b1c92750d45e07611a2fd07c61).
