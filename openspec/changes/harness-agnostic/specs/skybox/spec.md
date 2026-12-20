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
- **THEN** the system rejects it with a hint naming the explicit `skybox <harness>` form instead of forwarding it to the harness.
