# Spec Delta

## Purpose

Control whether a session container has open network egress or can reach only explicitly allowed host-loopback TCP ports, so local host services such as Ollama remain reachable without internet access.

## ADDED Requirements

### Requirement: Configurable network policy

`$XDG_CONFIG_HOME/skybox/config.json` SHALL support `network` (`open` default or `host-only`) and `host_loopback_ports` (unique TCP ports `1..=65535`, default empty). `skybox config get|set|unset --global network` SHALL edit the mode atomically; get reports the default `open` and unset refuses when unset. Invalid modes, ports, duplicates, and unknown fields MUST be refused before image preparation or state changes.

#### Scenario: Default open policy
- **WHEN** config omits `network` and no network flag is passed
- **THEN** the effective network mode is `open` and behavior matches the existing open container network.

#### Scenario: Configure host-only with an allowed host port
- **WHEN** the user runs `skybox config set --global network host-only` and sets `host_loopback_ports` to `[11434]`
- **THEN** subsequent launches use `host-only` with port `11434` forwarded from host loopback.

### Requirement: Per-launch network overrides

`skybox --network <open|host-only>` SHALL override the configured mode for that launch, and repeatable `--host-port <port>` SHALL replace the configured host-port list for that launch. `--host-port` without effective `host-only` MUST be refused. Invalid modes, non-integer or out-of-range ports, and conflicts MUST be refused before image preparation or container/state changes.

#### Scenario: CLI host-only launch with a host port
- **WHEN** the user runs `skybox --network host-only --host-port 11434`
- **THEN** the launch uses `host-only` with port `11434` forwarded from host loopback.

#### Scenario: Invalid network option is refused before state changes
- **WHEN** the user passes an unknown mode, a non-numeric or out-of-range port, or `--host-port` while the effective mode is `open`
- **THEN** skybox exits non-zero without preparing images, creating a container, or changing session state.

### Requirement: Host-only blocks off-host egress

In `host-only` mode the container SHALL have no traffic to addresses outside the host: IPv4 and IPv6 outbound TCP, UDP, ICMP, and DNS traffic to off-host destinations MUST fail, including DNS exfiltration paths. Only explicitly listed host-loopback TCP ports SHALL be forwarded into the container loopback, so a host service listening on `127.0.0.1:<port>` is reachable at `127.0.0.1:<port>` inside the container while unlisted host-loopback ports are not.

#### Scenario: Local Ollama is reachable without internet egress
- **WHEN** Ollama listens on host `127.0.0.1:11434` and a session runs with `host-only` and allowed port `11434`
- **THEN** the container can reach the Ollama API at `http://127.0.0.1:11434`, while outbound TCP, UDP, ICMP, and DNS to off-host destinations fails.

#### Scenario: Unlisted host-loopback service is not forwarded
- **WHEN** a host service listens on host loopback at a port not listed in `host_loopback_ports`
- **THEN** the container cannot reach that host-loopback port through the forwarded loopback path.

### Requirement: Host-only and VM forwarding

The default `open` mode SHALL keep forwarding the configured VM SSH loopback port range through rootless pasta. `host-only` mode MUST NOT implicitly forward the VM SSH range; it SHALL forward only the explicitly configured or passed host-loopback ports.

#### Scenario: Open mode keeps VM access
- **WHEN** a session runs in `open` mode
- **THEN** the container still maps the configured rootless pasta VM SSH loopback port range.

#### Scenario: Host-only mode does not open the VM range
- **WHEN** a session runs in `host-only` mode with no VM port listed
- **THEN** the VM SSH port range is not forwarded into the container.

### Requirement: Network policy drives container recreation

The effective network mode and host-loopback port list SHALL be part of the session container configuration fingerprint. A changed policy MUST cause a mismatched container to be recreated rather than reused; persistent session state SHALL be preserved across that recreation.

#### Scenario: Changing network policy recreates the session container
- **WHEN** a project's effective network mode or allowed host ports change and skybox runs again in that project
- **THEN** the existing session container is recreated with the new network arguments while its persistent session state remains.

### Requirement: One-off containers follow the configured policy

`skybox opencode` one-off containers SHALL use the configured network policy (and configured host-loopback ports); when it executes inside an already-running matching session container it SHALL inherit that container's policy. The policy applies identically to persistent and ephemeral session containers.

#### Scenario: Standalone one-off starts under host-only config
- **WHEN** config selects `host-only` with allowed port `11434` and the user runs `skybox opencode --help` outside a running session
- **THEN** the one-off container is created with the same host-only egress restrictions and allowed host port.

#### Scenario: Running session exec inherits policy
- **WHEN** the matching session container is already running in `host-only` mode and the user runs `skybox opencode auth list` in that project
- **THEN** the command executes inside that restricted container instead of creating an unrestricted one-off container.
