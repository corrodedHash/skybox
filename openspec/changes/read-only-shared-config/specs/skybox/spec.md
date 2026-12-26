# Spec Delta

## MODIFIED Requirements

### Requirement: Explicit agent-side OpenCode CLI

The system SHALL provide `skybox opencode <args>` as the explicit CLI for
agent-side OpenCode commands, running them in a container context with the
shared agent configuration and session home rather than on the host or as a
host OS user. It SHALL work without a running chat session container. The
shared configuration directory SHALL be mounted read-only in that container
context, while the shared provider auth file SHALL remain writable.

#### Scenario: Agent configuration commands

- **WHEN** the user runs `skybox opencode auth login`, `skybox opencode mcp list`, or another agent-side command
- **THEN** the command runs inside the agent container context with the session home and shared agent configuration paths, reads the shared configuration rather than the human's host home, and can write provider credentials to the shared auth file; shared configuration mutations must be performed by editing the shared files on the host because the config directory is read-only in the container.

#### Scenario: Shared configuration writes inside the container are refused

- **WHEN** an agent-side command attempts to modify a file in the shared configuration directory
- **THEN** the write fails because the shared configuration directory is mounted read-only, and the host-owned shared configuration remains unchanged.

#### Scenario: Agent-side CLI works with the service stopped

- **WHEN** the user runs `skybox opencode --help` while no session container is running
- **THEN** the command still runs in a container context without requiring a running chat session container.
