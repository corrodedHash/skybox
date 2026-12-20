# Spec Delta

## MODIFIED Requirements

### Requirement: Launch the agent chat client as a child

The system SHALL launch the selected harness's chat client inside the project's session container as a child process without forwarding harness flags. `skybox` SHALL remain the foreground process-group leader with its cwd in the host project directory while the in-container agent runs at the path-identical project path.

#### Scenario: Chat launch keeps terminal cwd tracking
- **WHEN** `skybox` launches the chat client in a project
- **THEN** `skybox` stays the foreground process-group leader with its cwd in the host project directory while the child runs the selected harness's chat client inside the session container at the path-identical project path.

#### Scenario: OpenCode arguments are not forwarded
- **WHEN** the user passes an OpenCode flag or subcommand other than an explicit skybox command or flag to plain `skybox`
- **THEN** the system rejects it instead of forwarding it to OpenCode.

#### Scenario: Harness arguments are not forwarded
- **WHEN** the user passes a harness flag or subcommand other than an explicit skybox command or flag to plain `skybox`
- **THEN** the system rejects it with a hint naming the explicit `skybox agent <harness>` form instead of forwarding it to the harness.

### Requirement: Explicit agent-side OpenCode CLI

The system SHALL provide `skybox agent <harness> <args>` for every built-in harness's agent-side commands, running them in a container context with that harness's shared agent configuration and session home rather than on the host. `skybox opencode <args>` SHALL remain a compatibility alias for `skybox agent opencode <args>`. It MUST work without a running session container and reject unknown harnesses before container or state changes.

#### Scenario: Agent configuration commands
- **WHEN** the user runs `skybox agent opencode auth login`, `skybox agent pi auth login`, or another agent-side command
- **THEN** the command runs inside the agent container context with the requested harness's shared agent configuration paths and the session home, reading or writing that harness's shared configuration and credentials rather than the human's host home.

#### Scenario: Agent-side CLI works with the service stopped
- **WHEN** the user runs `skybox agent pi --help` (or legacy `skybox opencode --help`) while no matching session container is running
- **THEN** the command still runs in a one-off container context without requiring a running chat session container.

#### Scenario: Unknown harness is refused
- **WHEN** the user runs `skybox agent <unknown>` or passes an unknown `--harness` name
- **THEN** the system rejects it without running a container or modifying state.
