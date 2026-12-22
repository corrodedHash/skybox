# Spec Delta

## Purpose

Define how the launcher resolves its installed binaries and built-in image
definitions from a compile-time install prefix, while keeping the runtime
`skybox-mcp` shim mount a single validated file.

## ADDED Requirements

### Requirement: Compile-time install layout

Skybox SHALL resolve installed companion binaries and built-in image
definitions from one compile-time install prefix configured by `SKYBOX_PREFIX`,
defaulting to `/usr` when unset or empty. For prefix `$prefix`, default paths
MUST be `$prefix/bin/skybox`, `$prefix/bin/skybox-bridge`,
`$prefix/bin/skybox-mcp`, `$prefix/bin/skybox-vm`, and
`$prefix/share/skybox/images`. A relative `SKYBOX_PREFIX` or one containing
`.` or `..` path components MUST be rejected at build time.

#### Scenario: Default prefix preserves packaged paths

- **WHEN** skybox is built without `SKYBOX_PREFIX` or with `SKYBOX_PREFIX`
  empty
- **THEN** the default bridge, VM, and `skybox-mcp` binaries resolve under
  `/usr/bin/` and the built-in image definitions directory resolves to
  `/usr/share/skybox/images`.

#### Scenario: Custom build prefix relocates defaults

- **WHEN** skybox is built with `SKYBOX_PREFIX=/nix/store/abc-skybox`
- **THEN** the default bridge and VM binaries resolve to
  `/nix/store/abc-skybox/bin/skybox-bridge` and
  `/nix/store/abc-skybox/bin/skybox-vm`, the default `skybox-mcp` source
  resolves to `/nix/store/abc-skybox/bin/skybox-mcp`, and the built-in image
  definitions directory resolves to
  `/nix/store/abc-skybox/share/skybox/images`.

#### Scenario: Invalid build prefix fails the build

- **WHEN** skybox is built with a relative `SKYBOX_PREFIX` or a value
  containing `.` or `..` path components
- **THEN** the build fails with a diagnostic naming `SKYBOX_PREFIX` and the
  invalid-prefix rule.

### Requirement: Runtime developer overrides

Skybox SHALL keep `SKYBOX_VM`, `SKYBOX_BRIDGE`, `SKYBOX_MCP`, and
`SKYBOX_IMAGES_DIR` as non-empty runtime overrides of the compiled defaults,
with unchanged validation semantics.

#### Scenario: Override shadows compiled default

- **WHEN** one of those environment variables is set to a non-empty path
- **THEN** the corresponding path uses that override regardless of the
  compiled prefix, while an unset or empty variable uses the compiled layout.

### Requirement: Prefix-relative single-file skybox-mcp shim mount

Skybox SHALL bind-mount the validated host `skybox-mcp` executable read-only
at `/usr/local/bin/skybox-mcp` in every persistent and one-off container. The
host source MUST be `SKYBOX_MCP` when set, otherwise `$prefix/bin/skybox-mcp`
from the compiled prefix (default `/usr/bin/skybox-mcp`), validated as a
regular non-symlink executable before image preparation or state changes. No
host `/usr` or prefix directory SHALL be mounted.

#### Scenario: Default and custom prefixes mount the single file

- **WHEN** a session container or one-off `skybox opencode` container starts
  from a default `/usr` build or a custom-prefix build
- **THEN** `/usr/local/bin/skybox-mcp` is a read-only bind mount of the single
  validated host `skybox-mcp` executable resolved from the compiled prefix (or
  `SKYBOX_MCP` override), and no host directory is mounted.

#### Scenario: Invalid shim source refuses before changes

- **WHEN** the resolved host `skybox-mcp` source is missing, non-executable, a
  directory, or a symlink
- **THEN** skybox refuses with a clear diagnostic before image preparation,
  container creation, or session state changes.
