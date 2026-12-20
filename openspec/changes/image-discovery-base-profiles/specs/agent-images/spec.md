# Spec Delta

## Purpose

Define the container images skybox ships and builds, how users provide and select them, and where toolchains and runtime installs live for containerized sessions.

## ADDED Requirements

### Requirement: Base profiles for Containerfiles

Built-in base profiles SHALL provide the invariant agent image contents (OpenCode, uid/gid 1000, and home mount targets); `skybox-mcp` remains launcher bind-mounted at runtime rather than baked into base profiles or extending images. A Containerfile SHALL select a profile with one `# skybox-base: <profile>` directive in its leading comment block; skybox SHALL prepare the profile first and pass its image reference as the `SKYBOX_BASE` build argument. A Containerfile without the directive SHALL build standalone with no injected base.

#### Scenario: Containerfile extends a base profile
- **WHEN** a selected Containerfile declares a known base profile and uses `ARG SKYBOX_BASE` with `FROM ${SKYBOX_BASE}`
- **THEN** skybox prepares that profile image first and builds the Containerfile with `SKYBOX_BASE` set to the profile image reference.

#### Scenario: Unknown or malformed base profile
- **WHEN** a Containerfile declares an unknown profile or more than one base directive
- **THEN** skybox refuses the image before building or changing project or session state.

#### Scenario: Standalone Containerfile
- **WHEN** a selected Containerfile has no `# skybox-base` directive
- **THEN** skybox builds it without preparing a profile or injecting `SKYBOX_BASE`.

### Requirement: Directory-discovered image definitions

Skybox SHALL discover each immediate directory under `$XDG_CONFIG_HOME/skybox/images/` as a user image named after the directory, using `<name>/Containerfile` as the definition and `<name>/` as the build context. Config-defined and directory-discovered images SHALL coexist; the same name in both is an error, and built-in names remain reserved.

#### Scenario: Image discovered from directory
- **WHEN** the user creates `$XDG_CONFIG_HOME/skybox/images/rust/Containerfile` and selects image `rust`
- **THEN** skybox validates and builds `rust` using that directory as its context.

#### Scenario: Duplicate definition
- **WHEN** an image name is defined both in `config.json` and as a directory under `$XDG_CONFIG_HOME/skybox/images/`
- **THEN** skybox refuses configuration validation with a duplicate-image error before changing state.

### Requirement: Strict image directory validation

When the conventional images directory exists, every entry in it MUST be a directory with a valid, non-reserved image name containing a readable regular `Containerfile`. Unexpected files, invalid names, and missing definitions MUST be refused as configuration errors before any session, container, or image build change.

#### Scenario: Stray entry rejected
- **WHEN** `$XDG_CONFIG_HOME/skybox/images/` contains a file, an invalid directory name, a reserved name, or a directory without a readable `Containerfile`
- **THEN** skybox refuses the configuration before running Podman or changing session state.

### Requirement: Cache-aware local image builds

For every local Containerfile image (built-in, base profile, or user-defined), skybox SHALL invoke Podman build preparation on each selected launch instead of skipping because the local tag exists, relying on Podman's layer cache to reuse unchanged steps and detect changed definitions, context files, or base image contents. Rebuilt image contents SHALL be reflected when an existing session container is reused.

#### Scenario: Changed context triggers rebuild
- **WHEN** a previously built user image's Containerfile, build context, or base profile image changes
- **THEN** the next launch invokes the build, produces the updated image, and recreates the session container if its previous image differs while preserving session state.

#### Scenario: Unchanged image reuses cache
- **WHEN** the image definition, context, and base are unchanged on a later launch
- **THEN** skybox still invokes the local build and the container builder reuses cached layers without requiring a clean rebuild.
