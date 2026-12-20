# Spec Delta

## MODIFIED Requirements

### Requirement: Rootless per-session container boundary

The system SHALL run OpenCode and its MCP children in one rootless Podman container per session with `--userns=keep-id`, mapping the non-root container agent user to the invoking host user. Container namespaces, explicit bind mounts, and the human-owned bridge SHALL be the boundary; the container MUST NOT see the host home, host credentials, or host toolchain, and container root must map to a subordinate uid. Every persistent session container and one-off `skybox opencode` container SHALL receive the validated single-file read-only host `/usr/bin/skybox-mcp` mount at `/usr/local/bin/skybox-mcp`; no host `/usr` directory is mounted.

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
