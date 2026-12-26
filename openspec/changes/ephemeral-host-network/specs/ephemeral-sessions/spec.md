# Spec Delta

## Purpose

Provide an opt-in per-run session mode whose session home, histories, worktrees, auth, and host state live in the runtime directory and are discarded when the run ends, without altering persistent sessions or the project tree.

## ADDED Requirements

### Requirement: Ephemeral launch uses runtime-only storage

`skybox --ephemeral` SHALL create a fresh per-run session whose `home/` (including histories, caches, and user-local installs), `worktrees/`, auth, and temporary host state live under `$XDG_RUNTIME_DIR/skybox/ephemeral/<ephemeral-id>/` (or the documented runtime fallback, normally tmpfs), mounted path-identically. It MUST NOT create or modify session data or host state under the persistent XDG session roots.

#### Scenario: Fresh ephemeral session paths
- **WHEN** the user runs `skybox --ephemeral` in a project
- **THEN** the session home, worktrees, auth, and host state are created under the runtime directory, the container mounts that session home path-identically, and no persistent session record or data is created for the run.

#### Scenario: Ephemeral writes do not reach persistent XDG state
- **WHEN** the agent writes files in its home or worktrees during an ephemeral run
- **THEN** those files exist only under the runtime directory for that run and not under the persistent XDG session roots.

### Requirement: Ephemeral state is discarded on exit and stale runs are cleaned

When the chat launched by `skybox --ephemeral` exits, whether successfully or with an error, skybox SHALL stop and remove the ephemeral container and delete the run's ephemeral data, state, runtime, and bootstrap directories. Running `skybox --ephemeral` again SHALL remove any stale ephemeral container or runtime residue from a previous interrupted run before starting a fresh run. Persistent session containers, records, and state MUST NOT be removed by ephemeral cleanup.

#### Scenario: Exit cleans the ephemeral run
- **WHEN** the OpenCode chat in an ephemeral run exits
- **THEN** the ephemeral container is removed and the ephemeral run directories are gone, while any persistent session for the same project remains unchanged.

#### Scenario: Next ephemeral launch replaces stale residue
- **WHEN** a previous ephemeral run was interrupted and left a stale ephemeral container or runtime directory
- **THEN** a new `skybox --ephemeral` launch removes that stale residue and starts with a fresh session home and state.

### Requirement: Ephemeral runs isolate the shared agent layer and auth

An ephemeral run SHALL mount the shared agent `config/opencode/` directory read-only when it exists, SHALL NOT mount or write the persistent shared `auth.json`, and SHALL NOT create or modify files in the persistent shared agent layer. It SHALL use a fresh writable ephemeral auth file initialized empty under the runtime directory; if no shared config exists it SHALL create a bootstrap config in the runtime directory instead of writing to the persistent shared layer.

#### Scenario: Shared auth is not exposed or modified
- **WHEN** a persistent shared `auth.json` exists and the user starts `skybox --ephemeral`
- **THEN** the container sees a fresh empty ephemeral auth file, the persistent auth file is neither mounted nor changed, and no files are created in the persistent shared agent layer.

#### Scenario: Shared config is reused read-only
- **WHEN** the shared agent config directory exists with an Ollama provider configuration
- **THEN** the ephemeral container reads that configuration read-only and can use it for the run without writing to it.

### Requirement: Ephemeral restrictions and persistent-session coexistence

`skybox --ephemeral` SHALL refuse `--bridge` before preparing images or changing state because bridge state, origins, and audit logs are persistent. An explicit `--image` with `--ephemeral` SHALL apply to that run only and MUST NOT update a persistent session's stored image override. Ephemeral sessions MUST NOT be registered in the persistent session record/list used by `skybox list`, `skybox unmount`, and `skybox session delete`.

#### Scenario: Bridge is refused for ephemeral sessions
- **WHEN** the user runs `skybox --ephemeral --bridge`
- **THEN** skybox exits non-zero with a clear refusal and creates no container, ephemeral files, or bridge process.

#### Scenario: Ephemeral coexists with a persistent session
- **WHEN** a persistent session exists for a project and the user runs `skybox --ephemeral` there
- **THEN** the ephemeral run uses its own container and runtime paths, leaves the persistent record, container, and state untouched, and `skybox list` continues to show only the persistent session.
