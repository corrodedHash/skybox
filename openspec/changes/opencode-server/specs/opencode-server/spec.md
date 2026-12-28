# Spec Delta

## Purpose

Run one explicit, authenticated OpenCode server per session container and
connect the required host OpenCode TUI to it, keeping agent execution and all
session configuration inside the container while the default `skybox`
experience remains "open a TUI window".

## ADDED Requirements

### Requirement: Required host OpenCode TUI client attached to a managed server

The system SHALL ensure an explicit per-session OpenCode server in the
persistent container and SHALL launch plain `skybox` as a required host
`opencode --server http://127.0.0.1:<host-port>` client. It MUST preserve
foreground process-group and host-cwd behavior, supply `OPENCODE_PASSWORD` only
in the child environment, refuse missing host `opencode` before state or image
changes, and MUST NOT launch an in-container TUI or use `service.json`.

#### Scenario: Plain skybox opens the host TUI attached to the session server

- **WHEN** the user runs `skybox` in a project directory with host `opencode`
  available
- **THEN** skybox ensures the session container and its explicit OpenCode
  server, launches `opencode --server http://127.0.0.1:<host-port>` as a child
  from the host project directory with `OPENCODE_PASSWORD` from the host-only
  session state, and does not invoke `podman exec` for the chat TUI.

#### Scenario: Host opencode is required

- **WHEN** the host `opencode` executable is missing or not executable
- **THEN** plain `skybox` exits non-zero with an actionable diagnostic before
  building images, creating session state, or starting containers.

#### Scenario: OpenCode arguments are not forwarded

- **WHEN** the user passes an OpenCode flag or subcommand to plain `skybox`
- **THEN** skybox rejects it with the `skybox opencode` hint instead of
  forwarding it to the host client.

#### Scenario: Chat client keeps terminal cwd tracking

- **WHEN** the host OpenCode TUI runs as skybox's child
- **THEN** skybox stays the foreground process-group leader with cwd at the
  host project and the child runs in the same foreground process group, while
  all agent tool execution happens through the in-container server.

### Requirement: Explicit per-session OpenCode server

The system SHALL run one explicit `opencode serve --hostname 0.0.0.0 --port
4096` process inside each persistent session container with the project and
session state mounts, shared read-only agent config, writable shared auth, and
the session bridge/runtime exposure. The server password SHALL be supplied from
the host-only session env file via `podman exec --env-file` and MUST NOT use
OpenCode's `serve --service` or write `service.json`.

#### Scenario: Server starts with the managed session

- **WHEN** plain `skybox` or `skybox serve` ensures a session
- **THEN** a detached in-container `opencode serve` runs in the project workdir
  with the stored password, and authenticated readiness is checked through the
  in-container `opencode session list --server` command before success is
  reported.

#### Scenario: Server startup failure is reported

- **WHEN** the selected image cannot run `opencode serve` or it never becomes
  ready with the stored password
- **THEN** skybox exits non-zero with a diagnostic and a failed readiness
  probe does not launch the host TUI.

#### Scenario: Healthy server is reused and unhealthy server is restarted

- **WHEN** the container is running and a readiness probe succeeds on a repeat
  launch
- **THEN** the server is not restarted; when the process is missing or
  unhealthy while the container matches, skybox stops any stale process and
  starts the server again with the stored endpoint and password.

### Requirement: Host-only server endpoint and password state

The host port, fixed container server port, and generated password SHALL live
only in user-private host-only session state (`server.json` and `server.env`
under the session state directory). The password MUST NOT be in `record.json`,
container labels, mounted files, or podman process arguments, and MUST NOT be
exposed beyond host loopback and the host-side server state.

#### Scenario: Secret and endpoint confinement

- **WHEN** an OpenCode server is created or used
- **THEN** its password is stored only in mode-0600 host-only state files, is
  passed to the container server through `--env-file` and to the host TUI
  through its environment, and is absent from record data, labels, mounts, and
  podman argv.

#### Scenario: Corrupt or symlinked state is refused

- **WHEN** `server.json` or `server.env` is corrupt, missing its companion,
  foreign-owned, or a symlink
- **THEN** skybox refuses instead of silently rotating credentials or writing
  through the link.

### Requirement: Loopback-only publication and port conflict handling

The persistent session container SHALL publish exactly one host port bound to
`127.0.0.1`, mapped to container port `4096`, while one-off containers publish
no ports. If a stored host port cannot be bound while a container is created or
recreated, skybox SHALL allocate another loopback port, update the host-only
state, report the change, and recreate the container with the new fingerprint.

#### Scenario: Loopback-only publication

- **WHEN** a persistent session container is created
- **THEN** its only published port is `--publish 127.0.0.1:<host-port>:4096`
  with no wildcard bind, LAN exposure, host networking, or additional published
  ports, while existing VM pasta forwarding remains unchanged.

#### Scenario: Port conflict on recreation

- **WHEN** a stored host port is no longer bindable and the container must be
  created or recreated
- **THEN** skybox selects a new `127.0.0.1` port, preserves the password,
  reports the updated endpoint, and recreates the container.

### Requirement: `skybox serve` endpoint command

The system SHALL provide `skybox serve [--bridge] [--image <name>]`, which
ensures the session container and server without launching the host TUI, prints
the loopback endpoint, password, and host-client hint to stdout, and rejects
other arguments without changing state. Repeated `skybox serve` calls SHALL
report the same endpoint and password while healthy without recreating the
container or restarting the server, and MUST NOT invoke host `opencode`.

#### Scenario: Start or query a server

- **WHEN** the user runs `skybox serve` in a project directory
- **THEN** skybox ensures the session and server, prints the loopback endpoint,
  password, and `OPENCODE_PASSWORD=<password> opencode --server <url>` hint,
  and exits successfully without launching a TUI.

#### Scenario: Repeated serve is idempotent

- **WHEN** `skybox serve` runs again while the server is healthy
- **THEN** it prints the same details and does not recreate the container or
  restart the server.

#### Scenario: Unsupported serve arguments are refused

- **WHEN** the user passes any argument other than `--bridge` or `--image` to
  `skybox serve`
- **THEN** skybox exits non-zero without creating or modifying session state or
  containers.

#### Scenario: Bridge opt-in mirrors chat launch

- **WHEN** the user runs `skybox serve --bridge`
- **THEN** the session bridge starts and is recorded like `skybox --bridge`,
  and a later `skybox serve` without `--bridge` does not start a new bridge.

### Requirement: Lifecycle, teardown, and container isolation

`skybox unmount` SHALL stop the container/server, clear server endpoint state
and bridge state while preserving persistent session data; `skybox session
delete` SHALL remove all session state including server files. The server and
host client MUST NOT add host mounts, host agent execution, credentials, or
capability bridge verbs.

#### Scenario: Unmount clears the endpoint

- **WHEN** the user runs `skybox unmount` for a session
- **THEN** the container and server stop, `server.json` and `server.env` are
  removed, bridge state is cleared, persistent session data remains, and other
  sessions are unchanged.

#### Scenario: Session delete removes server state

- **WHEN** the user runs `skybox session delete`
- **THEN** the container, server endpoint state, and remaining session state
  are removed without touching the project tree or other sessions.

#### Scenario: Client actions stay inside the container

- **WHEN** the host TUI drives file edits, shell commands, or MCP calls through
  the container server
- **THEN** those actions execute inside the session container with only the
  existing project, session, shared agent, `skybox-mcp`, and runtime mounts and
  have no host home, SSH keys, credentials, or host toolchain access.

#### Scenario: Bridge authority is unchanged

- **WHEN** the OpenCode server runs without a session bridge
- **THEN** `skybox-mcp` capability calls still fail with the existing
  no-bridge error, and with a bridge they use only the existing fixed verbs and
  recorded allowlist.
