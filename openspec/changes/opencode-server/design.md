# Design

## Context

See `proposal.md` for motivation and the delta specs for the behavioral
contract. Today `crates/skybox-cli` creates one persistent rootless Podman
container per canonical project and launches the OpenCode TUI with
`podman exec -it <container> opencode`. Containers publish no ports; the only
network option is `--network=pasta:-T,<vm-start>-<vm-end>` for reaching
host-loopback VM SSH ports, and the container remains isolated otherwise.

OpenCode v2 separates a server from its frontends. Verified against the
installed Arch package `opencode 2.6.4-1`:

- `opencode serve` starts the v2 API and web server. Defaults are
  `127.0.0.1:4096`; `--hostname` and `--port` override them.
- If neither `OPENCODE_SERVER_PASSWORD` nor `OPENCODE_PASSWORD` is set, the
  server generates a random password and prints it on startup. Setting either
  environment variable makes the server use that password and stops printing
  it. Both names are accepted by the server and by host clients in this
  version; the client error hint names `OPENCODE_PASSWORD`.
- Authentication is HTTP Basic with username `opencode` and that password.
  API routes such as `/api/session` and `/openapi.json` return `401` without
  the password or with a wrong password; the static web shell `/` is not an
  authentication check.
- A host client attaches with `opencode --server <url>`; server-backed
  subcommands such as `session list` and `api` also accept `--server`. There
  is no `attach` subcommand in 2.6.4. Because the project is mounted at its
  identical host path, a host client started from the project addresses the
  same project path the container server sees.
- The normal TUI starts or reuses an OpenCode background service
  (`opencode serve --service`) configured partly in the shared
  `$XDG_CONFIG_HOME/opencode/service.json`; that config is shared across
  sessions through the shared agent layer, so it is unsuitable for a
  per-session fixed host port.

Two existing constraints shape the implementation:

- `skybox-cli` must stay free of an HTTP/TLS stack and the egress crate (D14).
  The server is started and probed through `podman exec`/`opencode` commands
  inside the container, never with a host HTTP client dependency.
- The in-flight `harness-agnostic` change is not landed on the current base.
  This change is OpenCode-specific; if both land, `skybox serve` must require
  the OpenCode harness and refuse non-OpenCode harnesses until server support
  is designed for them.

## Goals / Non-Goals

**Goals:**

- One explicit, authenticated, loopback-only OpenCode server per opted-in
  project session, independent of host window count.
- Stable connection details while the server is healthy and safe restart after
  container recreation without losing persistent session state.
- A single OpenCode backend per session when the server is enabled, so a
  terminal TUI and GUI clients do not diverge across separate backends.
- Reuse all existing session, image, mount, bridge, and shared-layer rules;
  add no new host mounts and no host `opencode` invocation.

**Non-Goals:**

- A harness-neutral server abstraction or `skybox serve` for pi/other
  harnesses.
- Bundling a Desktop/TUI client on the host or making the host client part of
  skybox packaging.
- Fixed user-selected ports, multiple servers per session, remote/LAN/tunnel
  access, or a `skybox serve --stop` command (unmount stays the close path).
- Using OpenCode's `service.json` background-service configuration.
- Changing images, `skybox-mcp`, the bridge protocol/verbs, VM forwarding, or
  host-only state layout beyond one new private server state file.

## Decisions

### 1. Explicit `skybox serve` with host-only sticky server state

Add `skybox serve` as a project-scoped subcommand that accepts only the same
leading `--bridge` and `--image <name>` flags as `skybox`, ensures the session
container and optional bridge, starts/ensures the server, prints the loopback
URL and password connection hint, and returns without launching a TUI. The
presence of a private host-only file such as
`$XDG_STATE_HOME/skybox/sessions/<session-id>/server.json` (`0600`, validated
no-symlink/user-owned like other private state) marks the server as enabled
for that session. It stores the chosen loopback host port, the fixed container
server port, and the generated password. A companion private environment file
(or encoding derived from the same state) carries `OPENCODE_PASSWORD` for
`podman exec --env-file` so the password never appears in podman argv or
container labels. `record.json` is unchanged; the bridge allowlist parser and
schema stay untouched. Missing state means no server; corrupt state is refused
rather than silently rotating credentials.

- **Alternatives considered:** always-on server per session (wastes a port and
  process, changes default fingerprint/behavior for everyone); storing the
  password in `record.json` (couples a secret to the bridge-read allowlist
  record); passing the password via `podman run --env` or `podman exec --env`
  (leaks into host process argv/inspect output). **Reopen if** multiple
  server endpoints per session are needed or Desktop pairing requires server
  metadata in the record.

### 2. A standalone in-container `opencode serve`, not the background service

When enabled, `skybox serve` starts a dedicated server process inside the
existing session container with the project as working directory and the
existing session/shared mounts, using:

`opencode serve --hostname 0.0.0.0 --port 4096`

with `OPENCODE_PASSWORD` supplied only through the host-only env file passed
to `podman exec`. Binding `0.0.0.0` is required for the published port to
reach the process inside the container's pasta network namespace; the
container still has its own network namespace and the host side binds only
`127.0.0.1`. OpenCode's own service mode is not used because `service.json`
lives in the shared agent config and would affect every session, and its
ephemeral port/registration behavior is not a stable per-session contract.

- **Alternatives considered:** `opencode service set hostname/port` in the
  shared config (cross-session interference); running the server on the host
  (violates the sandbox and requires host GitHub/project authority); one
  shared server/container for all projects (violates one container per
  project and the mount allowlist); a Unix-socket-only server (OpenCode
  clients expect an HTTP URL and would need an extra proxy). **Reopen if**
  OpenCode provides per-session service configuration or a Unix-socket
  listener that clients natively support.

### 3. Loopback publish in the container spec and fingerprint

Extend `ContainerSpec` with an optional server binding (`host_port`, fixed
`container_port: 4096`) that is included in the configuration fingerprint. The
single argv generator adds exactly one publish mapping,
`--publish 127.0.0.1:<host_port>:4096`, only when enabled; default containers
emit none. It remains layered on the existing rootless pasta network argument
for the VM port range. The design assumes Podman can combine `--publish` with
the explicit pasta `-T` argument; implementation must verify this against
real rootless Podman. If the combination is rejected, the fallback is a
scoped pasta loopback forward in the same network argument (never
`--network=host`, wildcard binding, or widening the VM range).

Host port selection binds `127.0.0.1:0` with the standard library to choose an
available port (a local socket, not an HTTP stack), or uses Podman-assigned
ephemeral mapping if that proves simpler; the resulting port is stored. On
container recreation, a stored port that can no longer be bound is replaced
with a fresh loopback port and reported; no non-loopback fallback is allowed.
The publish mapping participates in the fingerprint so enabling, disabling, or
changing the port recreates the container (existing persistent state is kept).

- **Alternatives considered:** `--network=host` (exposes all container
  loopback ports and breaks network isolation); binding `0.0.0.0` on the host
  (LAN exposure); routing through a host-side proxy (new HTTP dependency,
  contradicts D14); not including the port in the fingerprint (stale publish
  mapping on reuse). **Reopen if** rootless pasta port publishing cannot be
  combined with the VM forwarding argument or produces a host-wide bind.

### 4. Server lifecycle, readiness, and a single backend

Server start is detached (`podman exec -d`, with the private env file),
preferably started through a small in-container shell wrapper that records a
PID in the session home and execs `opencode serve`, so an unhealthy process
can be stopped and restarted without host tooling. Readiness and authentication
are checked from the host by running the in-container OpenCode CLI against the
loopback endpoint (for example `opencode session list --server
http://127.0.0.1:4096` with `OPENCODE_PASSWORD` from the env file) with a
bounded retry; this verifies the API answers and the password works without
adding an HTTP crates. The server writes its normal logs under the session
home like any OpenCode process. `skybox serve` is idempotent: if the container
matches and readiness succeeds, it prints the stored endpoint/password without
touching the container or server; if the process is dead/unhealthy, it stops
any stale process and restarts it; it reports success only after readiness.

While `server.json` exists, both `skybox serve` and plain `skybox` ensure the
container with the publish mapping and ensure the server first. Plain `skybox`
then runs the TUI as a client of the managed server using `opencode --server
http://127.0.0.1:4096` and the env-file password, keeping the existing
foreground-process-group/host-cwd behavior. This avoids two OpenCode backends
writing the same session data. Without server state, plain `skybox` keeps its
current behavior unchanged.

`skybox unmount` already stops/removes the container and bridge; it additionally
removes the server state/env files (stopping server exposure while preserving
session data). `skybox session delete` removes the state directory as before.
`skybox list` does not print the password and does not need a new column;
`skybox serve` is the endpoint query/ensure command.

- **Alternatives considered:** leaving plain `skybox` on the default
  background service while a separate serve backend runs (split-brain
  sessions/DB contention); using `opencode serve --stdio` or redirecting
  clients through `podman exec` only (host clients need the loopback URL);
  adding a supervisor/systemd inside the container (violates no new
  services/container entrypoint assumptions). **Reopen if** OpenCode exposes
  a native server PID/lifecycle API that makes supervision simpler, or if
  mixing `skybox opencode` CLI commands with the server proves problematic
  enough to route them through the server.

### 5. Auth, output, and documentation contract

The server is always started with a generated password (never relying on
OpenCode's auto-print fallback); the token is generated when `serve` first
enables the session and reused across restarts until unmount/delete clears
state. `skybox serve` prints the URL `http://127.0.0.1:<host-port>`, the
password, and the host client hint `OPENCODE_PASSWORD=<password> opencode
--server http://127.0.0.1:<host-port>`. Password and URL output goes to
stdout only; no password enters logs, labels, argv, record data, or mounts.
Documentation uses valid nushell examples and states that enabling serve on an
existing session may recreate its container once and that host CLI/Desktop
clients are separate from the packaged skybox binaries.

- **Alternatives considered:** relying on OpenCode's generated password
  printed in server logs (fragile parsing, secret in logs); printing only a
  pairing link (version-dependent and not needed for the verified CLI flow);
  exposing without auth because the bind is loopback (local browser/process
  risk and OpenCode API allows command execution). **Reopen if** OpenCode
  changes its password env/flag names or auth scheme; tests/docs must track the
  pinned OpenCode behavior used by the image.

### 6. Boundary and harness scope

The server is just another process inside the existing session container,
started with the same user, capabilities, security options, mounts, and
runtime directory. No host files or credentials are added; all agent actions
reachable over its HTTP API execute in the container. The bridge remains
opt-in, per-session, Unix-socket-only, and unchanged. If `harness-agnostic`
lands first, `skybox serve` is gated on the OpenCode harness and refuses other
harnesses; a future harness descriptor can own its own server behavior.

- **Alternatives considered:** making `skybox serve` generic before a second
  harness exists (premature abstraction and unclear auth semantics); giving
  the server direct host GitHub access (violates D12/D21/D22). **Reopen if**
  another built-in harness gains a server/client model worth sharing.

## Risks / Trade-offs

- **Rootless pasta + publish compatibility** → verify with real rootless
  Podman during implementation; fall back to a scoped pasta loopback forward
  in the same network argument; never widen to host networking or wildcard
  binds.
- **Host port races or conflicts** → choose ports via loopback probe, retry
  and record a new port on bind failure, fail clearly rather than exposing on
  another interface; clients must reconnect to a reported changed URL.
- **Secret leakage into argv/logs** → keep the password in host-only 0600
  state and an env file passed with `podman exec --env-file`; assert absence
  from labels, argv, record, and logs in tests.
- **No in-container supervisor** → readiness + restart in `skybox`/`serve`,
  PID wrapper in session home for stale-process cleanup; container recreation
  always goes through the shared ensure path so the server is restarted.
- **Container recreation when enabling serve** → explicit message and docs;
  persistent session data is preserved, but an attached TUI is killed and
  must be relaunched (it then attaches to the managed server).
- **Two OpenCode processes touching one session database** → chat is attached
  to the managed server when enabled; document that `skybox opencode <args>`
  remains a separate CLI process and avoid long-running concurrent backends.
- **OpenCode version drift** → verified against 2.6.4-1 installed from Arch;
  keep the server command/auth handling isolated and add/update tests and docs
  when OpenCode's serve/auth contract changes.
- **Host client availability** → skybox does not install or invoke host
  `opencode`; users need their own OpenCode CLI/Desktop/Web client. CLI is
  verified now; Desktop/Web should accept the printed URL and password or
  pairing flow.

## Migration Plan

1. Land behind opt-in `skybox serve`; existing sessions publish no port and
   keep current behavior.
2. Enabling an existing session recreates its container once to add the
   loopback publish argument; persistent session data and shared auth survive,
   and `skybox unmount` / `session delete` clean the new server state.
3. Rollback to an older skybox ignores the new host-only server file; its
   fingerprint drops the publish mapping and recreates the container without a
   port, while session state remains usable. No record version migration and
   no packaging/image/version changes are required in the feature PR.
