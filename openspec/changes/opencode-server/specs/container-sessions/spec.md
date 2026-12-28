# Spec Delta

## MODIFIED Requirements

### Requirement: Rootless per-session container boundary

The system SHALL run OpenCode and its MCP children in one rootless Podman container per session with `--userns=keep-id`, explicit bind mounts, and the human-owned bridge as the boundary. The container MUST NOT see host home, credentials, or toolchain, and SHALL receive the read-only `skybox-mcp` mount; no host `/usr` directory is mounted. Persistent containers SHALL publish exactly one loopback-only server port (`127.0.0.1:<host-port>:4096`); one-off containers MUST publish none.

#### Scenario: Session container isolation
- **WHEN** the user runs `skybox` in a project directory
- **THEN** a rootless Podman container starts for that session running the managed OpenCode server and its MCP children, with the project, session state, single-file read-only `skybox-mcp` shim, and one loopback-only server publish mounted/configured, and no host home, SSH keys, GitHub credentials, host `/usr` directory, host toolchain paths, wildcard bind, or host networking.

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

#### Scenario: One-off containers publish no ports
- **WHEN** a one-off `skybox opencode` container is created
- **THEN** its podman arguments contain no published port mapping and only the existing rootless pasta VM forwarding is present.

#### Scenario: Persistent containers publish exactly one loopback port
- **WHEN** a persistent session container is created
- **THEN** its podman arguments contain exactly one `--publish 127.0.0.1:<host-port>:4096`, with no wildcard bind, host networking, LAN exposure, or additional published ports.

#### Scenario: Container boundary remains intact with the server port
- **WHEN** a session container has the loopback server port published
- **THEN** it still runs with the same rootless `keep-id` user namespace, non-root user, dropped capabilities, no-new-privileges, PID limit, private tmpfs, identical path mounts, read-only `skybox-mcp` shim, and `/run/skybox` runtime exposure, with no host home, SSH, credential, or toolchain mounts.
