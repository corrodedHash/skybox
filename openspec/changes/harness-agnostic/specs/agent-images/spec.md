# Spec Delta

## MODIFIED Requirements

### Requirement: Built-in and user-defined images

Skybox SHALL ship built-in image definitions for a containerized `default` OpenCode environment and a `pi` pi harness environment, and SHALL let users register additional images or Containerfile definitions in skybox configuration. Images MUST be self-contained with respect to toolchains and MUST NOT bake in host credentials or require a copy of `skybox-mcp`; a selected image SHALL be prepared before the session container starts and the launcher SHALL provide the validated `skybox-mcp` shim.

#### Scenario: Built-in image use
- **WHEN** the user starts a session without a project image selection or session override
- **THEN** skybox uses the built-in `default` image containing OpenCode and its toolchain (and not requiring a baked `skybox-mcp`), preparing or building it if absent before starting the container.

#### Scenario: Built-in pi image use
- **WHEN** the user selects the built-in `pi` image and prepares it without a local copy
- **THEN** skybox builds or reuses the shipped `pi` image definition containing pi and its runtime toolchain with no baked `skybox-mcp` or host credentials.

#### Scenario: User image registration
- **WHEN** the user registers a user Containerfile+context or prebuilt image definition in skybox configuration and selects it for a project
- **THEN** skybox validates and prepares that image and starts the session container from it, whether or not its image or context contains `skybox-mcp`, and an invalid definition or failed build/pull refuses the session without altering project or session state.

#### Scenario: No baked credentials
- **WHEN** a built-in or user image is inspected or run without mounts
- **THEN** it contains no host credentials or GitHub tokens.
