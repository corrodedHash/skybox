# Spec Delta

## ADDED Requirements

### Requirement: Opt-in loopback-only server port

Session containers SHALL publish no host ports by default. When `skybox serve`
enables the OpenCode server, the container MAY publish at most one server port
bound only to host loopback `127.0.0.1`; wildcard binds, host networking, LAN
exposure, and additional published ports MUST NOT be used, and existing
namespace, mount, capability, and bridge rules remain unchanged.

#### Scenario: Default containers publish no ports

- **WHEN** a persistent session container or one-off `skybox opencode`
  container is created without an enabled OpenCode server
- **THEN** its podman arguments contain no published port mapping and only the
  existing rootless pasta VM forwarding is present.

#### Scenario: Enabled server adds one loopback publish

- **WHEN** a session container is created for an enabled OpenCode server
- **THEN** podman publishes exactly one port at `127.0.0.1:<host-port>` mapped
  to the container's OpenCode server port, with no `--network=host`, wildcard
  address, or additional published ports.

#### Scenario: Container boundary remains intact

- **WHEN** a session container has the enabled server port published
- **THEN** it still runs with the same rootless `keep-id` user namespace,
  non-root user, dropped capabilities, no-new-privileges, PID limit, private
  tmpfs, identical path mounts, read-only `skybox-mcp` shim, and `/run/skybox`
  runtime exposure, with no host home, SSH, credential, or toolchain mounts.

#### Scenario: Other sessions remain isolated

- **WHEN** one session enables its OpenCode server
- **THEN** other session containers remain without published ports, the server
  endpoint is reachable only on host loopback rather than the LAN or other
  containers, and existing sessions keep their state and configuration.
