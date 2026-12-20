# Spec Delta

## Purpose

Let skybox run any built-in agent harness in the existing container, shared
configuration, session, and bridge boundary, with OpenCode and pi as built-in
choices selected per skybox or per session.

## ADDED Requirements

### Requirement: Harness selection and validation

The system SHALL resolve the effective harness from a per-session `--harness`
override, then configured `default_harness`, then `opencode`. It MUST validate
the selected harness before image preparation or any session or container
change and refuse unknown or invalid harness names without modifying state.

#### Scenario: Default harness remains OpenCode

- **WHEN** the user launches a session with no harness configuration or override
- **THEN** the session uses the `opencode` harness and existing OpenCode session behavior is unchanged.

#### Scenario: Configured default harness

- **WHEN** skybox configuration sets `default_harness` to a built-in harness name
- **THEN** sessions without a per-session override use that harness and `skybox list` reports it.

#### Scenario: Per-session harness override persists

- **WHEN** the user starts a session with `--harness <name>` for a built-in harness
- **THEN** the session stores that harness override, reuses it across later launches and container recreation, and preserves other sessions' selections.

#### Scenario: Invalid selection is refused before changes

- **WHEN** the user supplies an unknown or invalid harness name, or configuration names one
- **THEN** skybox exits non-zero with a clear diagnostic before building images, creating containers, or changing project or session state.

### Requirement: Harness-neutral shared agent layer

The system SHALL keep shared agent configuration under `$XDG_DATA_HOME/skybox/agent/` per harness, mounted into sessions at the paths the selected harness expects. Shared config, auth, and MCP registration SHALL be writable; the global `AGENTS.md` SHALL be read-only; session histories and caches MUST stay in per-session state.

#### Scenario: Shared layer paths follow the harness

- **WHEN** a session starts for a harness
- **THEN** its configured shared files are mounted at that harness's expected container paths and only its configured global `AGENTS.md` is mounted read-only.

#### Scenario: Existing shared files are preserved

- **WHEN** a shared config, auth, MCP, or global instructions file already exists
- **THEN** initialization leaves its contents unchanged and rejects symlinked or foreign-owned paths.

#### Scenario: Session state stays separate

- **WHEN** the agent writes histories, caches, or session files
- **THEN** they land in the session's own home/state directory rather than the shared agent layer or another session.

#### Scenario: Pi shared layer and MCP registration

- **WHEN** a pi session starts without existing pi configuration
- **THEN** skybox bootstraps `$XDG_DATA_HOME/skybox/agent/pi/` mounted at `<session-home>/.pi/agent`, with `mcp.json` registering the `skybox` stdio server at `/usr/local/bin/skybox-mcp`, `auth.json`, and read-only global `AGENTS.md`, while pi session files stay per-session.

### Requirement: Harness-neutral container command and recreation

The system SHALL derive the container mount list, mount-target placeholders,
harness environment, chat command, and one-off commands from the selected
harness descriptor. The harness identity and its mounts and environment MUST
be part of the container configuration fingerprint so changing harness
recreates the container without deleting session state.

#### Scenario: Chat launches the selected harness

- **WHEN** the user runs `skybox` in a project whose effective harness is set
- **THEN** the session container runs the sleep workload and `skybox` launches the selected harness's chat client inside it as a child.

#### Scenario: Switching harness recreates safely

- **WHEN** a session's effective harness changes for an existing session
- **THEN** the container is recreated with the new harness's mounts, environment, and command while the session state directory is preserved.

#### Scenario: Wrong-harness container is not reused

- **WHEN** an explicit `skybox agent <harness>` command runs in a project whose running session container belongs to a different harness
- **THEN** skybox does not execute the command in that container and instead uses a one-off container with the requested harness's shared mounts and environment, leaving the session record and running container unchanged.

#### Scenario: Mount surface stays unchanged

- **WHEN** container mounts are generated for any built-in harness
- **THEN** only the project, session state, that harness's shared agent files, the read-only `skybox-mcp` shim file, and the bridge runtime socket are mounted; host home, SSH, credentials, and tool directories remain forbidden.

### Requirement: Explicit agent-side harness CLI

The system SHALL provide `skybox agent <harness> <args>` for each built-in
harness, including `skybox agent opencode ...` and `skybox agent pi ...`, to
run that harness's CLI in a container context with shared configuration and,
in a known project, session state. Existing `skybox opencode <args>` SHALL
remain a compatibility alias for `skybox agent opencode <args>`. It MUST work
without a running chat container and MUST NOT run a host harness binary or
require sudo.

#### Scenario: Agent-side command updates shared configuration

- **WHEN** the user runs `skybox agent opencode auth login` or `skybox agent pi auth login` (or legacy `skybox opencode auth login`)
- **THEN** the command runs inside a container context using the requested harness's shared agent layer and session home without using a host harness binary or host configuration.

#### Scenario: One-off use without a running container

- **WHEN** the user runs `skybox agent pi --help` while no matching session container is running
- **THEN** skybox runs a one-off container with the pi command and exits without requiring a running chat session container.

#### Scenario: Unknown harness subcommand is refused

- **WHEN** the user runs a first argument that is not a skybox command, flag, or `agent`; or `skybox agent` names an unknown harness
- **THEN** skybox rejects it without running a container or modifying state, and its hint names the explicit `skybox agent <harness>` form and built-in harnesses.

### Requirement: Built-in harnesses and images

The system SHALL ship built-in descriptors for `opencode` and `pi`, and built-in image definitions `default` for OpenCode and `pi` for pi. Image selection SHALL remain independent of harness selection; the selected image MUST provide the selected harness binary, and missing binaries fail with a clear diagnostic.

#### Scenario: Built-in harness choices

- **WHEN** the user requests `opencode` or `pi`
- **THEN** skybox uses that built-in descriptor's command, shared-layer layout, placeholders, and environment.

#### Scenario: Built-in pi image

- **WHEN** the user prepares the built-in `pi` image without a local copy
- **THEN** skybox builds the shipped `pi` image definition containing pi and its runtime toolchain, with no baked host credentials.

#### Scenario: Missing harness binary in image

- **WHEN** the selected image does not contain the selected harness executable
- **THEN** launching the chat or harness CLI fails with a diagnostic naming the missing harness binary rather than falling back to a host binary.
