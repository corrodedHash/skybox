# Proposal

## Why

OpenCode v2's default TUI starts its background service and writes
`service.json` into `$XDG_CONFIG_HOME/opencode`, which collides with skybox's
read-only shared agent config mount and fails on fresh sessions. The TUI is
also a frontend for a server, so keeping the TUI inside the container with
OpenCode's implicit background service wastes the per-session backend model.

Run one explicit OpenCode server inside each session container and launch the
host OpenCode TUI as a thin client attached to it. The user still just runs
`skybox` and gets an OpenCode window, while the agent, tools, credentials, and
shared config stay inside the container.

## What Changes

- Make the host OpenCode TUI client required and make `skybox` launch it as
  `opencode --server http://127.0.0.1:<host-port>` with the session password in
  `OPENCODE_PASSWORD`, keeping the existing foreground process-group/cwd
  behavior. Refuse early with an actionable diagnostic when host `opencode` is
  missing.
- Start one explicit per-session `opencode serve --hostname 0.0.0.0 --port 4096`
  inside the persistent container with the password supplied through a
  host-only env file (`podman exec --env-file`), check readiness through the
  in-container OpenCode CLI, and never use OpenCode's background-service
  `service.json`.
- Persist the per-session host port and generated password only in private
  host-only state (`server.json`/`server.env`), include the binding in the
  container fingerprint, and publish exactly one `127.0.0.1:<host-port>:4096`
  port on the persistent session container (no wildcard bind, host network, or
  additional ports). Reallocate a busy port on container creation/recreation.
- Add `skybox serve [--bridge] [--image <name>]` to ensure/report the endpoint
  and password without launching the TUI, and update `skybox unmount` to clear
  server endpoint state while preserving session data.
- Keep `skybox opencode <args>` in the container and make server-backed CLI
  invocations use `--standalone` (except `service`/`serve`) so fresh read-only
  shared config never needs `service.json`. Shared `config/opencode/` remains
  read-only for the in-container server; the host TUI does not use it for
  execution.
- Add host `opencode` to the Arch package dependencies and Nix wrapper PATH.
- **Decisions:** narrows the `container-sessions` network boundary to allow
  exactly one loopback-published server port on each persistent session
  container. Keeps D1/`keep-id`, D2, D12/D21/D22, D14 (no HTTP/TLS stack in
  `skybox-cli`), D17, and the VM invariants. Shared config remains read-only;
  auth remains writable for the server.
- **Out of scope:** fallback to in-container TUI, servers for non-OpenCode
  harnesses, LAN/remote exposure, multiple servers per session, user-selected
  ports, changing the bridge/MCP protocol, or changing built-in image
  definitions.

## Capabilities

### New Capabilities

- `opencode-server`: explicit per-session OpenCode server lifecycle, loopback
  endpoint/password confinement, host TUI attachment, `skybox serve`, and
  teardown.

### Modified Capabilities

- `container-sessions`: persistent session containers publish one loopback-only
  server port; one-off containers publish none.
- `skybox`: plain `skybox` launches the required host OpenCode TUI as a
  `--server` client; `skybox opencode` stays in-container and uses
  `--standalone` to avoid background-service config writes.

## Impact

- **Code:** `crates/skybox-cli/src/{main.rs,podman.rs,server.rs}` plus tests in
  `crates/skybox-cli/src/podman.rs` and
  `crates/skybox-cli/tests/container_sessions.rs`.
- **State:** adds mode-0600 host-only `server.json` and `server.env` under
  `$XDG_STATE_HOME/skybox/sessions/<session-id>/`; never mounted, never in
  `record.json`/labels/podman argv.
- **Packaging:** `packaging/PKGBUILD` depends on `opencode` and bumps `pkgrel`;
  `nix/package.nix` wraps `opencode` into PATH. No built-in image definitions
  or product version bump.
- **Docs/specs:** `README.md`, `AGENTS.md`, `openspec/config.yaml`, and the
  `opencode-server`/`container-sessions`/`skybox` specs.
