# Spec Delta

## MODIFIED Requirements

### Requirement: Shared agent configuration and global AGENTS.md

The system SHALL keep a shared per-user agent layer under
`$XDG_DATA_HOME/skybox/agent/` (default `~/.local/share/skybox/agent/`),
separate from per-session state, holding provider authentication, OpenCode
configuration, MCP registration, and a global `AGENTS.md`. This layer SHALL be
available to every session at the paths OpenCode expects, with shared
configuration read-only and provider authentication writable in containers;
project `AGENTS.md` files remain in their project trees.

#### Scenario: Shared login and config across sessions

- **WHEN** the user runs `skybox opencode auth login` or edits shared OpenCode config/MCP registration on the host for one project
- **THEN** credentials are stored in the shared auth file and host-edited config/MCP registration is visible to sessions for other projects.

#### Scenario: Global AGENTS.md applies to all sessions

- **WHEN** a shared global `AGENTS.md` exists in the shared agent layer
- **THEN** it is presented to OpenCode as read-only global instructions in
  every session while a project's own `AGENTS.md` remains in the project tree.

#### Scenario: Session data stays per-session

- **WHEN** the agent writes session histories, caches, or user-local installs
- **THEN** they land in the session state directory rather than the shared
  agent layer or another session's state.

## ADDED Requirements

### Requirement: Shared configuration is read-only in containers

The system SHALL mount the shared
`$XDG_DATA_HOME/skybox/agent/config/opencode/` directory read-only at
`<session-home>/.config/opencode` (including global `AGENTS.md`) in every
persistent and one-off container, so agents cannot modify shared config, MCP
registration, agent definitions, or global instructions. Shared files SHALL be
edited on the host. Shared provider auth SHALL remain writable at
`<session-home>/.local/share/opencode/auth.json`.

#### Scenario: Shared configuration is read-only in containers and host-edited

- **WHEN** a session container or one-off `skybox opencode` container starts
- **THEN** the shared configuration directory is mounted read-only at
  `<session-home>/.config/opencode`, including the global `AGENTS.md`, so
  writes attempted inside the container fail, while edits made on the host to
  that shared directory are visible in every session.

#### Scenario: Host-edited MCP registration is shared across sessions

- **WHEN** the user edits shared `opencode.json`/MCP registration on the host
  in the shared agent layer
- **THEN** the updated configuration is visible to sessions for other projects,
  and the shared configuration directory remains read-only inside those
  containers.
