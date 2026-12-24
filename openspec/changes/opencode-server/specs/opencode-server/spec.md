# Spec Delta

## Purpose

Lets a session container expose an opt-in, authenticated OpenCode server on
host loopback so OpenCode frontends can attach to several project sessions
without one TUI window per project.

## ADDED Requirements

### Requirement: Opt-in per-session OpenCode server

The system SHALL provide `skybox serve`, which ensures the current project's
session, image, and container like `skybox` and starts an OpenCode server
inside that container without launching a chat TUI. It SHALL accept `skybox`'s
leading `--bridge` and `--image` flags, reject other arguments, and MUST NOT
run a host `opencode` binary.

#### Scenario: Start server from a project

- **WHEN** the user runs `skybox serve` in a project directory
- **THEN** skybox ensures that project's session container, starts an OpenCode
  server inside it with the project and session state mounts and project
  working directory, does not launch a TUI, does not invoke host `opencode`,
  prints the loopback endpoint and password connection details, and exits
  successfully.

#### Scenario: Bridge opt-in mirrors chat launch

- **WHEN** the user runs `skybox serve --bridge`
- **THEN** the session bridge starts and is recorded like `skybox --bridge`,
  and when `skybox serve` runs without `--bridge` it does not start a new
  bridge.

#### Scenario: Unsupported arguments are refused

- **WHEN** the user passes any argument other than `--bridge` or `--image` to
  `skybox serve`
- **THEN** skybox rejects the command with a non-zero exit and does not create
  or modify session state or containers.

#### Scenario: Sessions without serve stay unchanged

- **WHEN** a session has never enabled `skybox serve`
- **THEN** its persistent and one-off containers publish no ports and run no
  OpenCode server process beyond their normal chat or CLI behavior.

### Requirement: Loopback endpoint and password authentication

An enabled server SHALL publish exactly one host port bound to `127.0.0.1`,
mapped to the container's OpenCode server port, and MUST require OpenCode's
password authentication using a generated session password. The endpoint and
password SHALL live only in host-only session state and MUST NOT be mounted
into the container or exposed beyond host loopback.

#### Scenario: Loopback-only publication

- **WHEN** a container is created with an enabled OpenCode server
- **THEN** its only published port is bound to `127.0.0.1` and forwards to the
  container's OpenCode server port, with no wildcard bind, LAN exposure, host
  networking, or additional published ports, while the existing VM pasta
  forwarding remains unchanged.

#### Scenario: Authenticated client access

- **WHEN** an OpenCode client sends an API request without the session password
  or with a wrong password
- **THEN** the request is rejected, and when the client uses the endpoint and
  password printed by `skybox serve` it can list and use the session's
  OpenCode sessions.

#### Scenario: Secret and endpoint confinement

- **WHEN** an enabled OpenCode server is running
- **THEN** its password is stored only in a user-private host-only session
  state file, is not in the session record allowlist, container labels,
  mounted files, or podman process arguments, and is only shown to the user by
  `skybox serve` and provided in the environment of the in-container server
  and any attached in-container client.

#### Scenario: Host port conflict is handled

- **WHEN** the stored host port cannot be bound while creating a container for
  an enabled server
- **THEN** skybox selects another available loopback port, records it, and
  reports the updated endpoint instead of binding to a non-loopback address or
  another interface.

### Requirement: Idempotent connection details and server restart

Repeated `skybox serve` calls SHALL report the same endpoint and password while
the session server is healthy and MUST NOT recreate the container or restart a
healthy server. If the server process is missing or unhealthy while the
container matches, `skybox serve` SHALL start it again with the stored endpoint
and password before reporting success.

#### Scenario: Repeated serve is idempotent

- **WHEN** the user runs `skybox serve` again while the session container and
  server are healthy
- **THEN** skybox prints the same endpoint and password without recreating the
  container or restarting the server.

#### Scenario: Container recreation restarts the server

- **WHEN** the session container was removed, stopped, or recreated while
  server state exists, including after a host reboot
- **THEN** the next `skybox serve` or `skybox` ensures the container with the
  stored loopback publish, starts the server with the stored password and
  endpoint if available, and preserves persistent session data.

#### Scenario: Unhealthy server is restored

- **WHEN** the session container is running but the OpenCode server process is
  missing or fails authenticated readiness
- **THEN** `skybox serve` starts it again and reports success only after the
  server accepts authenticated requests, exiting non-zero with a diagnostic if
  it cannot become ready.

#### Scenario: Startup failure is reported

- **WHEN** the selected image cannot run `opencode serve` or the server cannot
  become ready
- **THEN** skybox exits non-zero with a diagnostic naming the failure instead
  of printing a working endpoint.

### Requirement: Server lifecycle and chat client attachment

While server state exists for a session, `skybox` SHALL ensure that server runs
and SHALL launch its chat TUI as a client of that server instead of starting a
separate OpenCode backend. `skybox unmount` SHALL stop the server and remove the
server endpoint state while preserving session data; `skybox session delete`
SHALL remove the server state with the rest of the session.

#### Scenario: Chat attaches to the managed server

- **WHEN** a session has an enabled OpenCode server and the user runs `skybox`
- **THEN** skybox ensures the server is ready, launches the in-container chat
  TUI as a client of that server with the session password, keeps the existing
  terminal process-group and host-cwd behavior, and does not start a second
  OpenCode backend.

#### Scenario: Chat without a server is unchanged

- **WHEN** a session has no enabled OpenCode server and the user runs `skybox`
- **THEN** the chat launch behaves as before without a published port or
  `skybox serve` process.

#### Scenario: Unmount clears the endpoint

- **WHEN** the user runs `skybox unmount` for a session with an enabled server
- **THEN** the container and server stop, the host-only server endpoint and
  password state is removed, persistent session data is preserved, and other
  sessions are unchanged.

#### Scenario: Session delete removes server state

- **WHEN** the user runs `skybox session delete` for a session with an enabled
  server
- **THEN** the container, server, endpoint state, and remaining session state
  are removed without touching the project tree or other sessions.

### Requirement: Server preserves container isolation

The OpenCode server SHALL run inside the existing session container with the
same non-root user, dropped capabilities, no-new-privileges, mount allowlist,
and bridge socket as the chat agent. Exposing it MUST NOT add host mounts,
host credentials, host command execution, or bridge verbs.

#### Scenario: Client actions stay inside the container

- **WHEN** a host OpenCode client drives file edits or shell commands through
  the server
- **THEN** those operations run inside the session container with only the
  existing project, session, shared agent, `skybox-mcp`, and runtime mounts and
  have no host home, SSH keys, credentials, or host toolchain access.

#### Scenario: Bridge authority is unchanged

- **WHEN** the OpenCode server runs without a session bridge
- **THEN** `skybox-mcp` capability calls still fail with the existing
  no-bridge error, and when a session bridge is enabled they use only the
  existing fixed verbs and recorded allowlist rather than granting direct
  GitHub authority through the server.
