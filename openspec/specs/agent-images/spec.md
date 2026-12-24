# agent-images Specification

## Purpose

Define the container images skybox ships and builds, how users register and select them, and where toolchains and runtime installs live for containerized sessions.

## Requirements

### Requirement: Built-in and user-defined images

Skybox SHALL ship built-in image definitions for a containerized OpenCode environment and SHALL let users register additional image or Containerfile definitions. Images MUST be self-contained with respect to toolchains and MUST NOT bake in host credentials or require `skybox-mcp`; a selected image SHALL be prepared before the session container starts, and the launcher SHALL supply the read-only `skybox-mcp` host bind mount to every container.

#### Scenario: Built-in image use
- **WHEN** the user starts a session without a project image selection or session override
- **THEN** skybox uses a built-in image containing OpenCode and its toolchain (and not requiring a baked `skybox-mcp`), preparing or building it if it is not present locally before starting the container, and the container receives `/usr/local/bin/skybox-mcp` through the runtime mount.

#### Scenario: User image registration
- **WHEN** the user registers a user Containerfile+context or prebuilt image definition in skybox configuration and selects it for a project
- **THEN** skybox validates and prepares that image and starts the session container from it, whether or not its image or context contains `skybox-mcp`, and an invalid definition or failed build/pull refuses the session without altering project or session state.

#### Scenario: No baked credentials
- **WHEN** a built-in or user image is inspected or run without mounts
- **THEN** it contains no host credentials or GitHub tokens.
### Requirement: Image selection per project and per-session override

The system SHALL resolve the session image with precedence: a per-session override, then the image selected for the project tree in skybox configuration, then a built-in default. An image override SHALL apply to that session across container restarts without changing project configuration or other sessions; changing the effective image MUST NOT delete session state.

#### Scenario: Project tree selection
- **WHEN** skybox configuration selects an image for a project tree and the session has no override
- **THEN** containers for that project start from the configured image and `skybox list` shows that image.

#### Scenario: Per-session override
- **WHEN** the user supplies an image override for a session
- **THEN** that session uses the override on the current and subsequent container starts, while project configuration and other sessions keep their own selection, and session state is preserved.

#### Scenario: Override precedence
- **WHEN** a project has a configured image and the session has a different override
- **THEN** the session override wins over project configuration.
### Requirement: No host toolchains or runtime system package installation

The container MUST NOT mount host toolchains or host tool directories; the single validated read-only `skybox-mcp` shim file mount is launcher plumbing, not a host toolchain. Because the agent runs as a non-root user with capabilities dropped, system package installation at runtime MUST NOT be possible; toolchains belong in the selected image and user-local installs belong in session state.

#### Scenario: Host tooling not mounted
- **WHEN** a session container runs
- **THEN** host tool directories and host toolchains are not present, the only host `/usr` mount is the single read-only `skybox-mcp` shim file, and tools are provided by the image.

#### Scenario: Runtime package installation refused
- **WHEN** the agent attempts to install a system package inside the container
- **THEN** the attempt fails because the agent is non-root and system paths and capabilities are not available.

#### Scenario: User-local installs persist
- **WHEN** the agent installs a tool into its session home directory
- **THEN** it remains available in that session after the container is removed and recreated.
### Requirement: Runtime-provided skybox-mcp shim

Skybox SHALL provide `skybox-mcp` to every persistent session container and one-off `skybox opencode` container as a validated, read-only, single-file host bind mount at `/usr/local/bin/skybox-mcp`, not baked into images or required in build contexts. The launcher SHALL validate the host source as a regular, executable, non-symlink file and refuse before image preparation or session state changes otherwise. No other host `/usr` path SHALL be mounted.

#### Scenario: Shim available in every container
- **WHEN** a session container or one-off `skybox opencode` container starts from any built-in, user Containerfile, or prebuilt image
- **THEN** `/usr/local/bin/skybox-mcp` is the host's validated `skybox-mcp` executable mounted read-only, whether or not the image already contains a file at that path.

#### Scenario: Containerfile context omits the shim
- **WHEN** the user registers a Containerfile image whose context contains no `skybox-mcp` file
- **THEN** image preparation succeeds and the container still gets `/usr/local/bin/skybox-mcp` from the launcher.

#### Scenario: Missing or invalid host shim refuses
- **WHEN** the host `/usr/bin/skybox-mcp` (or the `SKYBOX_MCP` developer override) is missing, non-executable, a directory, or a symlink
- **THEN** skybox refuses with a clear diagnostic before image preparation, container creation, or session state changes.

#### Scenario: Only the single shim file is mounted
- **WHEN** a container's mounts are inspected
- **THEN** the sole host `/usr` path is the single read-only `/usr/bin/skybox-mcp` file; no host `/usr` directory, toolchain directory, home, SSH, or credential path is mounted.
