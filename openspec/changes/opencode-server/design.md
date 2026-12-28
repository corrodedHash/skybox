# Design

## Context

OpenCode v2 separates a server from frontends. Verified against the installed
`opencode 2.6.4`:

- `opencode serve` starts the v2 API/web server; `--hostname`/`--port` set its
  listener. With `OPENCODE_PASSWORD` supplied, it does not generate/persist a
  password and does not need `service.json`.
- Without `OPENCODE_SERVER_PASSWORD`/`OPENCODE_PASSWORD`, it generates a random
  password and prints it.
- A normal TUI/CLI without `--server`/`--standalone` uses the background
  service (`opencode serve --service`) and writes
  `$XDG_CONFIG_HOME/opencode/service.json` (password/port); that write fails
  with `EROFS` against skybox's read-only shared agent config on fresh configs.
- A host client connects with `--server <url>` and `OPENCODE_PASSWORD`; it does
  not run local MCP servers or write `service.json`. `opencode session list
  --server <url>` with the password works as an in-container readiness check.
- `opencode --standalone` runs a private server for the process and also avoids
  `service.json`; `service` and `serve` reject the global `--standalone` flag.

Existing constraints remain: `skybox-cli` has no HTTP/TLS stack (D14), the
container is the security boundary, shared `config/opencode/` is mounted
read-only (including global `AGENTS.md`), shared `auth.json` is writable, and
session state must stay path-identical.

## Goals / Non-Goals

**Goals:**

- Keep the user experience: `skybox` opens an OpenCode TUI window.
- One explicit server per session container and one host TUI client per launch.
- No `service.json` dependency; shared config stays read-only.
- Host-only endpoint/password state, one loopback-only published port.
- Idempotent server startup/reuse and clear failure diagnostics.

**Non-Goals:**

- Fallback to in-container TUI (user explicitly chose host opencode required).
- Servers for non-OpenCode harnesses, remote/LAN exposure, user-chosen ports,
  multiple servers per session, or host-side agent execution.
- Changing the bridge/MCP protocol, built-in images, or VM forwarding.

## Decisions

### 1. Required host OpenCode TUI as a `--server` client

`skybox` launches host `opencode --server http://127.0.0.1:<host-port>` with
`OPENCODE_PASSWORD` only in the child environment. `skybox` stays the
foreground process-group leader with host cwd, so terminal cwd tracking remains
host-side. Host `opencode` is resolved from `PATH` (with the `SKYBOX_OPENCODE`
developer/test override used by tests) and missing/non-executable host opencode
refuses before image preparation or state changes.

- **Alternatives considered:** falling back to in-container `--standalone` when
  host opencode is absent (rejected by the user: host opencode is required);
  keeping the in-container TUI and using `--standalone` only (rejected because
  the chosen architecture is host TUI + container server); running host TUI
  with its own background service (would create a host backend and split
  authority). **Reopen if** host `opencode` cannot be packaged for a supported
  distribution or the host/container protocol version drift becomes blocking.

### 2. Explicit in-container server, never OpenCode background service

`skybox` ensures the persistent container with binding `127.0.0.1:<host-port>`
→ container `4096`, then probes `opencode session list --server
http://127.0.0.1:4096` inside the container with `--env-file server.env`. If
unhealthy it stops any stale server PID and starts a detached:
`podman exec --detach --env-file server.env --workdir <project> <container> sh
-c 'echo $$ > /tmp/.skybox-opencode-server.pid && exec opencode serve
--hostname 0.0.0.0 --port 4096'`.
Readiness retries are bounded (5s) and startup/readiness failure reports a
diagnostic without launching the TUI. Binding `0.0.0.0` inside the container is
required for the published port; the host side binds only `127.0.0.1`.

- **Alternatives considered:** OpenCode `serve --service`/`service.json`
  (writes into read-only shared config and is user-global, not per-session);
  making shared config writable (regresses host-owned config invariant);
  per-session writable `service.json` mount (keeps background-service complexity
  and one-off container conflicts). **Reopen if** OpenCode changes `serve`
  auth/CLI readiness behavior.

### 3. Host-only server state and loopback publish

State is stored as mode-0600 `server.json` (`host_port`, `password`) and
`server.env` (`OPENCODE_PASSWORD=<password>`) under the existing host-only
session state directory. Both reject symlinks, foreign ownership, and corrupt
content. The password never appears in `record.json`, labels, mounts, or podman
argv; server execs use `--env-file` and the host client gets it via environment.
The binding is hashed into the container fingerprint. Persistent containers
emit exactly one `--publish 127.0.0.1:<host-port>:4096`; one-off containers emit
none. If a stored port is unavailable on create/recreate, a fresh loopback port
is allocated, state updated, the change reported, and the container recreated
with the new fingerprint.

- **Alternatives considered:** storing the password in `record.json` (couples a
  secret to the bridge allowlist record); passing password in `--env` argv
  (leaks in process list/labels); wildcard bind or host network (exposure);
  not hashing the port (stale publish mapping). **Reopen if** multiple endpoints
  per session or a non-loopback client is required.

### 4. `skybox serve` and `skybox opencode`

`skybox serve [--bridge] [--image <name>]` runs the same session/server setup
without launching host opencode and prints URL/password/client hint to stdout;
it is idempotent for a healthy server and rejects other arguments before
changes. `skybox opencode <args>` remains in-container (running session exec or
one-off container) and never invokes host opencode; `opencode_command` injects
`--standalone` for server-backed commands, skipping `service`/`serve` which
reject the global flag and explicit `--standalone`/`--server` arguments. This
keeps fresh read-only shared config free of `service.json` writes on the CLI
path too.

- **Alternatives considered:** requiring `skybox serve` opt-in before using a
  server (default launch would stay broken on fresh configs); routing
  `skybox opencode` through the managed server (one-off containers have isolated
  network namespaces and some commands do not use a server). **Reopen if**
  OpenCode makes all CLI commands accept `--standalone` or exposes a shared
  client endpoint for one-off containers.

### 5. Keep shared config for the server; host client uses host settings

The in-container server still reads the shared `$XDG_DATA_HOME/skybox/agent/`
layer: `opencode.json` (MCP `skybox` command `/usr/local/bin/skybox-mcp`),
agents/commands/skills, global `AGENTS.md`, and writable `auth.json`. The host
TUI is a thin client and does not need the shared container config; it must not
use it for execution because host-side plugins/settings would run outside the
container. Shared config is not deleted or mounted elsewhere.

- **Alternatives considered:** pointing host client at the shared config
  directory (would load container-intended plugins/config host-side);
  eliminating shared config (server still needs MCP registration, global
  instructions, agent definitions, and auth). **Reopen if** OpenCode offers a
  mode where the server supplies all client config and host settings are
  unnecessary.

### 6. Unmount, delete, and packaging

`skybox unmount` removes `server.json`/`server.env` (after stopping the
container) and keeps session data; `session delete` removes the entire state
directory. Arch adds runtime dependency `opencode` and bumps `pkgrel`; Nix adds
`opencode` to the wrapper PATH; no product version bump and no image change.
Host/container OpenCode version drift is accepted (client warns on mismatch).

- **Alternatives considered:** optional host opencode without packaging
  dependency (contradicts required host client and "no change" experience);
  adding opencode to images only (host client still required). **Reopen if**
  packaging cannot guarantee a compatible host binary.

## Risks / Trade-offs

- Host/container OpenCode version drift → client warns; packaging pins a host
  package while container image pulls current Arch OpenCode.
- Loopback port conflict/race → allocate/check on create/recreate, report new
  endpoint; host TUI relaunched by next `skybox` uses new state.
- Host TUI still reads the user's normal host OpenCode UI config; agent
  execution remains inside the container because it is a `--server` client.
- Multiple host TUI windows in one project each launch a client against the
  same managed server; server state is shared per session, not per window.
- Rootless Podman publish combined with pasta `-T` must be smoke-tested on a
  real host; tests assert argv and fall back only if real Podman rejects.
