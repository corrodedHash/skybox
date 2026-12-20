# Spec Delta

## REMOVED Requirements

### Requirement: Export project into the synthetic server workspace

**Reason**: Replaced by a rootless Podman container per session with the project bind-mounted at its identical absolute host path; the synthetic `/var/lib/opencode-agent/coding` workspace, idmapped mounts, and basename target collisions no longer exist.

**Migration**: Run `skybox` in the project directory. The project is mounted at its host path in the session container and session state lives under `$XDG_DATA_HOME/skybox/sessions/<session-id>/`; no host mount or coding-root target is created. See the `container-sessions` capability.

### Requirement: List and unmount live exports

**Reason**: The live mount table under the coding root is retired; sessions, containers, and persistent state replace exports.

**Migration**: Use `skybox list` to inspect sessions and `skybox unmount [project]` to stop and remove a session's container while keeping its state. Use `skybox session delete [project|id]` to remove persistent state explicitly. `skybox --unmount` remains refused.

### Requirement: Isolated agent runtime

**Reason**: The dedicated `opencode-agent` OS user, `agent-workspace` group, systemd service, `write-sidecar`, `/run/opencode-agent/server.json`, and `MemoryDenyWriteExecute` service unit are retired in favour of a rootless Podman session container.

**Migration**: Sessions run in a rootless Podman container with `--userns=keep-id`; see the `container-sessions` capability. Provider auth and OpenCode configuration move to the shared agent layer under `$XDG_DATA_HOME/skybox/agent/`; no service or sidecar needs to be started.

## MODIFIED Requirements

### Requirement: Launch the agent chat client as a child

The system SHALL launch the OpenCode chat client inside the project's session container as a child process without forwarding OpenCode flags. `skybox` SHALL remain the foreground process-group leader with its cwd in the host project directory while the in-container TUI runs at the path-identical project path.

#### Scenario: Chat launch keeps terminal cwd tracking
- **WHEN** `skybox` launches the chat client in a project
- **THEN** `skybox` stays the foreground process-group leader with its cwd in the host project directory while the child runs the OpenCode TUI inside the session container at the path-identical project path.

#### Scenario: OpenCode arguments are not forwarded
- **WHEN** the user passes an OpenCode flag or subcommand other than an explicit skybox command or flag to plain `skybox`
- **THEN** the system rejects it instead of forwarding it to OpenCode.

### Requirement: Explicit agent-side OpenCode CLI

The system SHALL provide `skybox opencode <args>` as the explicit CLI for agent-side OpenCode commands, running them in a container context with the shared agent configuration and session home rather than on the host or as a host OS user. It SHALL work without a running chat session container.

#### Scenario: Agent configuration commands
- **WHEN** the user runs `skybox opencode auth login`, `skybox opencode mcp add ...`, or another agent-side command
- **THEN** the command runs inside the agent container context with the session home and shared agent configuration paths, and reads or writes the agent's shared configuration and credentials rather than the human's host home.

#### Scenario: Credential commands share OpenCode V2 credentials
- **WHEN** the user runs `skybox opencode auth login`, `auth logout`, `auth import`, or `auth switch` in a known or unknown project directory
- **THEN** the command reconciles the session or one-off credential database with the shared V2 snapshot before it runs and, after success, exports the resulting credentials back to the shared snapshot. A one-off container uses a private scratch data directory with `HOME=/home/agent` and the shared mounts, so credentials persist in the shared layer instead of being discarded with the container.

#### Scenario: Agent-side CLI works with the service stopped
- **WHEN** the user runs `skybox opencode --help` while no session container is running
- **THEN** the command still runs in a container context without requiring a running chat session container.

### Requirement: Human-bridged capabilities only

The system SHALL expose GitHub write actions only through the human-owned `skybox-bridge`, using a credential-free `skybox-mcp` shim in the container and fixed validated verbs over a session-scoped Unix socket. Only the bridge socket is exposed to the container; the allowlist comes from the human launcher's record of the session's exported project(s), and the remote is snapshotted on the host at launch.

#### Scenario: No capability without a bridge
- **WHEN** no `skybox --bridge` session bridge is running
- **THEN** the agent-facing MCP shim still advertises the capability tools and answers a capability call with a no-bridge error instead of failing the MCP server.

#### Scenario: Export allowlist and recorded remote
- **WHEN** the agent invokes a capability verb
- **THEN** the bridge resolves `repo` against the human launcher's recorded exported project(s) for that session, accepts subdirectories, rejects paths outside them (including session worktrees), and rejects any remote that does not match the `remote.origin.url` snapshot taken on the host at session launch.

#### Scenario: Socket-only bridge exposure
- **WHEN** a session container is created with a bridge
- **THEN** only the session's bridge socket is exposed inside the container, the bridge's state, origin snapshots, and audit log remain on the host outside the container mounts, and one bridge/socket belongs to that session.

#### Scenario: Fixed verbs and argv-only execution
- **WHEN** the agent calls `open_pr`, `list_issues`, `get_issue`, or `create_issue`
- **THEN** the bridge validates the fixed verb's arguments, rejects unknown verbs or unsafe values, and invokes `git`/`gh` with an argument vector and no shell.

#### Scenario: Open pull request validation
- **WHEN** the agent calls `open_pr`
- **THEN** the branch must exist locally, use an allowed prefix (`feat/`, `fix/`, `docs/`, `chore/`, `refactor/`, `test/`, `perf/`, `build/`, `ci/`, or `style/`), differ from the default branch, not already exist on the recorded remote at a different commit, and any optional `base` must be a valid existing remote branch different from `branch`; otherwise the bridge refuses without pushing.

#### Scenario: Issue verbs are bounded
- **WHEN** the agent calls `list_issues`, `get_issue`, or `create_issue`
- **THEN** `list_issues` bounds `state` to open/closed/all and `limit` to 1–100, `get_issue` requires a valid issue number, and `create_issue` requires a single non-blank title line and bounded Markdown body sent on stdin.

#### Scenario: Same-uid peer is an accepted limitation
- **WHEN** the agent connects to the session bridge under `--userns=keep-id`
- **THEN** `SO_PEERCRED` reports the human uid and is not used to distinguish the sandboxed agent from human processes; the bridge still validates verbs, the recorded allowlist, and the recorded remote, and the socket is exposed only to the intended session.

#### Scenario: Unmount revokes capability immediately
- **WHEN** the session is closed with `skybox unmount`, deleted, or its exported-project record is removed while a bridge is running
- **THEN** subsequent capability calls for that session are refused or impossible because the container/bridge is stopped and the bridge re-reads the recorded allowlist on every call.

### Requirement: Read-only live-exports MCP resource

The system SHALL expose `skybox://exports` as a read-only MCP resource listing the session's exported project(s), without requiring a bridge or credential and without adding any write verb.

#### Scenario: List exports resource
- **WHEN** an MCP client reads `skybox://exports`
- **THEN** the shim returns the session's exported project(s) with project name, absolute path visible in the container, and host source when resolvable, does not list session worktrees as exports, and serves the resource without a bridge or credential.

## ADDED Requirements

### Requirement: List, close, and delete sessions

The system SHALL provide `skybox list`, `skybox unmount [project]`, and `skybox session delete [project|id]` for session lifecycle. Listing SHALL report known sessions; closing SHALL stop and remove a session's container and bridge while preserving its state; deletion SHALL explicitly remove session state. Retired `--unmount` SHALL remain refused.

#### Scenario: List sessions
- **WHEN** the user runs `skybox list`
- **THEN** the system prints each known session with its project path, session identifier, image, and container state (running or stopped), reports when there are no sessions, and works without a running container.

#### Scenario: Close session without deleting state
- **WHEN** the user runs `skybox unmount` in a session's project or `skybox unmount <project|id>` matching a listed session
- **THEN** the system stops and removes that session's container and bridge, preserves its persistent session state, and leaves other sessions unchanged.

#### Scenario: Delete session state explicitly
- **WHEN** the user runs `skybox session delete` in a project or with a listed project/session identifier
- **THEN** the system stops and removes any container and bridge for that session and deletes its persistent session state and host-side session record, without touching the project tree or other sessions.

#### Scenario: Unknown or ambiguous target is refused
- **WHEN** `skybox unmount` or `skybox session delete` is given a target that matches no session or is ambiguous
- **THEN** the system refuses and exits non-zero without changing any session.

#### Scenario: Retired flag is refused
- **WHEN** the user runs `skybox --unmount`
- **THEN** the system rejects the flag and prints the `skybox unmount [project]` hint without stopping or deleting anything.
