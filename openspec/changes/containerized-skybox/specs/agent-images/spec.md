# Spec Delta

## Purpose

Define the container images skybox ships and builds, how users register and select them, and where toolchains and runtime installs live for containerized sessions.

## ADDED Requirements

### Requirement: Built-in and user-defined images

Skybox SHALL ship built-in image definitions for a containerized OpenCode environment that includes `skybox-mcp`, and SHALL let users register additional images or Containerfile definitions in skybox configuration. Images MUST be self-contained with respect to toolchains and MUST NOT bake in host credentials; a selected image SHALL be prepared before the session container starts.

#### Scenario: Built-in image use
- **WHEN** the user starts a session without a project image selection or session override
- **THEN** skybox uses a built-in image containing OpenCode and `skybox-mcp`, preparing or building it if it is not present locally before starting the container.

#### Scenario: User image registration
- **WHEN** the user registers a user image or Containerfile definition in skybox configuration and selects it for a project
- **THEN** skybox validates and prepares that image and starts the session container from it, and an invalid definition or failed build refuses the session without altering project or session state.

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

The container MUST NOT mount host toolchains or host tool directories. Because the agent runs as a non-root user with capabilities dropped, system package installation at runtime MUST NOT be possible; toolchains belong in the selected image and user-local installs belong in session state.

#### Scenario: Host tooling not mounted
- **WHEN** a session container runs
- **THEN** host tool directories and host toolchains are not present and tools are provided by the image.

#### Scenario: Runtime package installation refused
- **WHEN** the agent attempts to install a system package inside the container
- **THEN** the attempt fails because the agent is non-root and system paths and capabilities are not available.

#### Scenario: User-local installs persist
- **WHEN** the agent installs a tool into its session home directory
- **THEN** it remains available in that session after the container is removed and recreated.
