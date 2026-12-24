# Proposal

## Why

Working on several projects in parallel currently means one OpenCode TUI
process and terminal window per project. OpenCode v2 splits the agent into a
server and frontends (TUI, desktop, web), so a session's agent can keep
running in its container while one GUI or thin client connects to several
servers. Skybox already keeps one persistent container per project; exposing an
opt-in, authenticated OpenCode server from that container lets users drive
parallel sessions without either sharing a container across projects or
turning a GUI into a host-level agent that bypasses the sandbox.

## What Changes

- Add `skybox serve [--bridge] [--image <name>]`, which ensures the current
  project's session container and bridge like `skybox` does, starts an
  `opencode serve` process inside that container, and prints the loopback
  endpoint and password needed by OpenCode clients. It does not launch a TUI
  and never runs a host `opencode` binary.
- Publish exactly one host loopback port (`127.0.0.1:<host-port>` to the
  container's OpenCode server port) only for a session whose server has been
  explicitly enabled; other sessions and default containers publish no ports.
  The host port and generated password live in host-only session state, and
  the password is required for API authentication.
- Keep server exposure sticky for the life of the session state: repeated
  `skybox serve` calls return the same endpoint/password without recreating a
  healthy container, container recreation/reuse restarts the server as needed,
  and `skybox unmount` stops it and removes the endpoint state while
  preserving persistent session data. When a session has an enabled server,
  plain `skybox` launches its TUI as a client of that server instead of
  starting a second backend.
- Keep the existing container boundary, mounts, non-root capabilities, image
  selection, shared agent layer, bridge verbs/socket, MCP shim, VM behavior,
  and egress crate split unchanged.
- **Decisions:** this change does not supersede any existing decision. It
  explicitly narrows the network boundary in
  `container-sessions`: one opt-in loopback-published server port is allowed
  per session when `skybox serve` is enabled. It keeps D1/`keep-id`, D12/D21/
  D22 (human-owned bridge), D14 (no HTTP/TLS stack in `skybox-cli`), D17
  (version source), and the VM invariants.
- **Out of scope:** servers for non-OpenCode harnesses, bundling or launching
  a host OpenCode Desktop/TUI client, LAN or remote exposure, automatic
  server startup for every session, a `skybox serve --stop` command separate
  from `unmount`, user-defined server flags/ports, and changing the bridge or
  MCP protocol.

## Capabilities

### New Capabilities

- `opencode-server`: opt-in per-session OpenCode server lifecycle, loopback
  endpoint and password authentication, idempotent connection details,
  server-backed chat client attachment, and teardown.

### Modified Capabilities

- `container-sessions`: adds the container network-exposure requirement for
  the optional loopback-published server port while keeping all other
  isolation and mount behavior unchanged.

## Impact

- **Code:** `crates/skybox-cli/src/main.rs`, `podman.rs`, `session.rs` (or a new
  small host-only server-state module), plus tests in
  `crates/skybox-cli/tests/container_sessions.rs`. No changes to
  `skybox-bridge`, `skybox-mcp`, `skybox-policy`, `skybox-egress`,
  `skybox-proto`, or `vm/`.
- **State:** adds a host-only, 0600 server endpoint/password file under the
  existing `$XDG_STATE_HOME/skybox/sessions/<session-id>/` directory; never
  mounted into the container and never placed in labels, argv, or the record
  allowlist.
- **Packaging/release:** no image definition, `packaging/`, or `flake.nix`/`nix/`
  change; version bump remains a post-merge release task.
- **Docs/specs:** `README.md` and `AGENTS.md` updates for the command,
  networking exception, and client usage; specs for `opencode-server` and
  `container-sessions`.
- **Compatibility:** existing sessions publish no port and keep current
  behavior. Enabling a server on an existing session may recreate its
  container once to add the loopback publish argument; persistent session
  state is preserved.
