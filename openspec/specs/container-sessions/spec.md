# container-sessions Specification

## Purpose

Provide the rootless Podman per-session boundary, path-identical project and state mounts, persistent session state and reuse, and shared agent configuration for the containerized agent.

## Requirements

### Requirement: Rootless per-session container boundary

The system SHALL run OpenCode and its MCP children in one rootless Podman container per session with `--userns=keep-id`, mapping the container agent user to the invoking host user. Container namespaces, explicit bind mounts, and the human-owned bridge SHALL be the boundary; the container MUST NOT see host home, credentials, or toolchain. Persistent and one-off containers SHALL receive the validated read-only `skybox-mcp` bind mount; no host `/usr` directory is mounted.

#### Scenario: Session container isolation
- **WHEN** the user runs `skybox` in a project directory
- **THEN** a rootless Podman container starts for that session running OpenCode and its MCP children, with the project, session state, and single-file read-only `skybox-mcp` shim mounted and no host home, SSH keys, GitHub credentials, host `/usr` directory, or host toolchain paths mounted.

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
### Requirement: Path-identical project and session mounts

The system SHALL bind-mount the canonical project directory and the per-session state directory into the container at their identical absolute host paths, without a synthetic `/workspace` path. The container `$HOME` SHALL be the session's `home/` directory at that same absolute path, and worktrees SHALL live in the session state tree rather than the container writable layer.

#### Scenario: Project path identity
- **WHEN** a session starts in a project directory
- **THEN** inside the container the project is at the same absolute path as on the host, edits are immediately visible in both, and git metadata and worktree paths remain valid on the host.

#### Scenario: Worktree survives container recreation
- **WHEN** the agent creates a git worktree in the session worktree directory and the container is removed and recreated
- **THEN** the worktree is still usable on the host and in the new container at the same absolute paths.

#### Scenario: Session state home
- **WHEN** the container starts
- **THEN** `$HOME` inside it is the session's `home/` directory at the same absolute path as on the host, and files written there persist in the session state directory.
### Requirement: Persistent session state and explicit deletion

Per-session state SHALL live under `$XDG_DATA_HOME/skybox/sessions/<session-id>/` (default `~/.local/share/skybox/sessions/<session-id>/`), owned by the invoking user, and hold session `home/` (histories, caches, user-local installs) and `worktrees/`. Stopping, killing, or removing a container MUST NOT delete session state; deletion SHALL be explicit only and there SHALL be no automatic garbage collection in v1.

#### Scenario: Default state location and ownership
- **WHEN** the first session is created for a project directory
- **THEN** its state directory is created under the XDG data home path for skybox sessions, owned by the invoking user, with `home/` and `worktrees/` inside.

#### Scenario: Container removal preserves state
- **WHEN** the session container is stopped, killed, or removed and `skybox` is run again in the same project
- **THEN** the same session state, histories, caches, and user-local installs are present in the new container.

#### Scenario: No automatic cleanup
- **WHEN** a session is no longer running and no explicit deletion command is issued
- **THEN** its state directory remains on disk until the user explicitly deletes the session.
### Requirement: Session reuse per project directory

In v1 the system SHALL map each canonical project directory to one persistent logical session with a stable identifier. Running `skybox` again in the same project SHALL reuse that session's state and attach to or recreate its container; a different project directory SHALL map to a different session. Multiple named sessions and multi-project sessions are deferred to v2.

#### Scenario: Same project resumes same session
- **WHEN** the user runs `skybox` again in the same project directory, even through a different path spelling or after the container was removed or the host rebooted
- **THEN** the canonical directory resolves to the same session identifier and existing session state is reused without creating a duplicate session.

#### Scenario: Different projects get separate sessions
- **WHEN** the user runs `skybox` in two different project directories
- **THEN** each directory maps to its own session state directory and container, and one session's state does not appear in the other.

#### Scenario: Concurrent terminal reuses session container
- **WHEN** the session container is already running and the user runs `skybox` again in the same project
- **THEN** `skybox` attaches the chat client to that session container rather than creating a second session or container.
### Requirement: Shared agent configuration and global AGENTS.md

The system SHALL keep a shared per-user agent layer under `$XDG_DATA_HOME/skybox/agent/` (default `~/.local/share/skybox/agent/`), separate from per-session state, holding provider authentication, OpenCode configuration, MCP registration, and a global `AGENTS.md`. This layer SHALL be available to every session at the paths OpenCode expects; project `AGENTS.md` files remain in their project trees.

#### Scenario: Shared login and config across sessions
- **WHEN** the user runs `skybox opencode auth login` or `skybox opencode mcp add ...` for one project
- **THEN** the credentials and MCP registration are stored in the shared agent layer and are visible to sessions for other projects.

#### Scenario: Global AGENTS.md applies to all sessions
- **WHEN** a shared global `AGENTS.md` exists in the shared agent layer
- **THEN** it is presented to OpenCode as global instructions in every session while a project's own `AGENTS.md` remains in the project tree.

#### Scenario: Session data stays per-session
- **WHEN** the agent writes session histories, caches, or user-local installs
- **THEN** they land in the session state directory rather than the shared agent layer or another session's state.
