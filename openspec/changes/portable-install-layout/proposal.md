# Proposal

## Why

The launcher's installed paths (`/usr/bin/skybox-vm`, `/usr/bin/skybox-bridge`,
`/usr/bin/skybox-mcp`, and `/usr/share/skybox/images`) are hardcoded in
several modules. That matches the Arch package layout but prevents packaging
under a different install prefix (for example `/nix/store/<hash>-skybox` or
`/opt/skybox`) without relying on runtime environment overrides that are meant
for development and tests.

## What Changes

- Add one compile-time install layout in
  `crates/skybox-cli/src/install.rs`, driven by `SKYBOX_PREFIX` at build time
  (unset or empty defaults to `/usr`). It derives `$prefix/bin/skybox`,
  `$prefix/bin/skybox-bridge`, `$prefix/bin/skybox-mcp`,
  `$prefix/bin/skybox-vm`, and `$prefix/share/skybox/images`, with a pure
  layout constructor for tests.
- Replace the hardcoded `/usr` defaults in `main.rs` (VM binary), `bridge.rs`
  (bridge binary), `podman.rs` (`skybox-mcp` binary), and `images.rs` (built-in
  image definitions directory) with that layout. The existing runtime
  `SKYBOX_VM`, `SKYBOX_BRIDGE`, `SKYBOX_MCP`, and `SKYBOX_IMAGES_DIR`
  overrides and all validation semantics remain unchanged as developer/test
  overrides.
- Make the runtime `skybox-mcp` shim's host source distribution-neutral: it
  resolves to `$prefix/bin/skybox-mcp` (default `/usr/bin/skybox-mcp`) and is
  still validated as one regular executable file and bind-mounted read-only at
  `/usr/local/bin/skybox-mcp` in every container.
- Update `README.md`, `AGENTS.md`, and `openspec/config.yaml` wording for the
  compile-time prefix and prefix-neutral shim mount, and add this change's
  delta spec and design.

**Supersedes/narrows:** No `Dn` decision is superseded. The
runtime-skybox-mcp-mount requirement for the single read-only host shim file is
narrowed from a fixed `/usr/bin/skybox-mcp` host source to the compiled install
prefix's `$prefix/bin/skybox-mcp` (default `/usr/bin/skybox-mcp`); it remains
exactly one validated regular executable file mounted at
`/usr/local/bin/skybox-mcp`, and no host `/usr` directory or toolchain
directory may be mounted. Default `/usr` behavior is unchanged.

**Out of scope:** Changing the Arch package layout or `packaging/PKGBUILD`
(including version or `pkgrel`), adding a runtime `SKYBOX_PREFIX` override,
exe-relative or `PATH`-based binary discovery, supporting multiple prefixes in
one build, non-Arch packaging, or changing the container mount security model
or fixed bridge verbs.

## Capabilities

### New Capabilities

- `installation`: compile-time install prefix layout for installed binaries and
  built-in image definitions, plus the prefix-relative single-file runtime
  `skybox-mcp` shim mount.

### Modified Capabilities

- None.

## Impact

- **Code:** `crates/skybox-cli/src/install.rs` (new layout abstraction),
  `crates/skybox-cli/src/main.rs`, `crates/skybox-cli/src/bridge.rs`,
  `crates/skybox-cli/src/podman.rs`, `crates/skybox-cli/src/images.rs`, and
  their unit tests.
- **Docs/specs:** `README.md`, `AGENTS.md`, `openspec/config.yaml`, and this
  change's `specs/installation/spec.md`, `design.md`, and `tasks.md`.
- **No packaging change:** `packaging/PKGBUILD` keeps installing under `/usr`
  (the default prefix), so no `pkgrel` or version bump is needed.
