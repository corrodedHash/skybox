# Spec Delta

## MODIFIED Requirements

### Requirement: Rootless per-session container boundary

The system SHALL run the selected agent harness and its MCP children in one rootless Podman container per session with `--userns=keep-id`, mapping the non-root container agent user to the invoking host user. Container namespaces, explicit bind mounts, and the human-owned bridge SHALL be the boundary; the container MUST NOT see the host home, host credentials, or host toolchain, and container root must map to a subordinate uid.

#### Scenario: Session container isolation
- **WHEN** the user runs `skybox` in a project directory
- **THEN** a rootless Podman container starts for that session running the selected harness and its MCP children, with the project and session state mounted and no host home, SSH keys, GitHub credentials, or host toolchain paths mounted.

#### Scenario: Runtime shim mount and validation
- **WHEN** a session container or one-off `skybox opencode` container starts
- **THEN** `/usr/local/bin/skybox-mcp` is a read-only bind mount of the validated host `/usr/bin/skybox-mcp` regular executable, and a missing, non-executable, directory, or symlink source refuses before image preparation or state changes.

#### Scenario: File ownership under keep-id
- **WHEN** the agent creates or modifies a file in the mounted project or session state
- **THEN** the file is stored on the host owned by the invoking user, while the container's non-root user maps to that user and container root maps to a subordinate uid.

#### Scenario: Container runs non-root without capabilities
- **WHEN** the session container is created
- **THEN** it runs as a non-root user with Linux capabilities dropped and no-new-privileges set, and container root does not grant host root.

#### Scenario: Writable-plus-executable memory is allowed
- **WHEN** tools inside the container use JIT or writable-plus-executable memory such as V8/WASM or `hk`
- **THEN** they run because the container boundary does not enable `MemoryDenyWriteExecute` or an equivalent W^X denial.

### Requirement: Shared agent configuration and global AGENTS.md

The system SHALL keep a shared per-user agent layer under `$XDG_DATA_HOME/skybox/agent/` (default `~/.local/share/skybox/agent/`), separate from per-session state, holding provider authentication, harness configuration, MCP registration, and a global `AGENTS.md` per harness. This layer SHALL be available to every session at the paths the selected harness expects; project `AGENTS.md` files remain in their project trees, and global `AGENTS.md` is read-only in sessions.

#### Scenario: Shared login and config across sessions
- **WHEN** the user configures a harness or registers an MCP server for one project
- **THEN** the resulting config and credentials are stored in that harness's shared agent layer and are visible to sessions for other projects.

#### Scenario: Global AGENTS.md applies to all sessions
- **WHEN** a shared global `AGENTS.md` exists in the selected harness's shared agent layer
- **THEN** it is presented to that harness as global instructions read-only in every session while a project's own `AGENTS.md` remains in the project tree.

#### Scenario: Session data stays per-session
- **WHEN** the agent writes session histories, caches, or user-local installs
- **THEN** they land in the session state directory rather than the shared agent layer or another session's state.
