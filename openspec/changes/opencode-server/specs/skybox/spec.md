# Spec Delta

## MODIFIED Requirements

### Requirement: Launch the agent chat client as a child

The system SHALL launch the required host OpenCode TUI as a child attached to the session's in-container server via `opencode --server http://127.0.0.1:<host-port>` with `OPENCODE_PASSWORD` from host-only state. It SHALL stay foreground process-group leader with host project cwd, reject user OpenCode flags, refuse missing host `opencode` before state/image changes, and MUST NOT launch an in-container TUI or use `service.json`.

#### Scenario: Chat launch keeps terminal cwd tracking
- **WHEN** the user runs `skybox` in a project
- **THEN** skybox stays the foreground process-group leader with its cwd in the host project directory while the host OpenCode client runs as its child in the same process group, connected to the session's in-container server at the path-identical project path.

#### Scenario: OpenCode arguments are not forwarded
- **WHEN** the user passes an OpenCode flag or subcommand other than an explicit skybox command or flag to plain `skybox`
- **THEN** the system rejects it instead of forwarding it to OpenCode.

#### Scenario: Missing host client is refused early
- **WHEN** the host `opencode` executable is missing or not executable
- **THEN** plain `skybox` exits non-zero with an actionable diagnostic before preparing images, creating session state, or starting containers.

### Requirement: Explicit agent-side OpenCode CLI

The system SHALL provide `skybox opencode <args>` as the explicit agent-side CLI, running commands in a container with shared config and session home rather than host or host OS user. It SHALL work without a running chat container and MUST NOT invoke host `opencode`. Server-backed commands SHALL get `--standalone` except `service`/`serve` and explicit `--server`/`--standalone`.

#### Scenario: Agent configuration commands
- **WHEN** the user runs `skybox opencode auth login`, `skybox opencode mcp add ...`, or another agent-side command
- **THEN** the command runs inside the agent container context with the session home and shared agent configuration paths, and reads or writes the agent's shared configuration and credentials rather than the human's host home.

#### Scenario: Agent-side CLI works with the service stopped
- **WHEN** the user runs `skybox opencode --help` while no session container is running
- **THEN** the command still runs in a container context without requiring a running chat session container.

#### Scenario: Agent-side CLI avoids background-service writes
- **WHEN** the user runs a server-backed agent-side command such as `skybox opencode run ...` or `skybox opencode session list`
- **THEN** the in-container OpenCode invocation receives `--standalone` and does not write `service.json` into the read-only shared agent config.
