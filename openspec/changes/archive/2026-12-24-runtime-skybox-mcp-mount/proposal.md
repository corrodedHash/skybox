# Proposal

## Why

Every user Containerfile currently has to copy `skybox-mcp` into its build
context, because the built-in image baked the binary into its context and user
images were expected to do the same. That couples image authoring to skybox
internals and leaves prebuilt images without the shim unless their authors know
to include it.

## What Changes

- Bind-mount the installed host binary `/usr/bin/skybox-mcp` read-only at
  `/usr/local/bin/skybox-mcp` in every persistent session container and every
  one-off `skybox opencode` container. No image or Containerfile context needs
  to contain `skybox-mcp`.
- Validate the host shim source as a regular executable file (not a symlink or
  directory) before image preparation or session state changes; keep
  `SKYBOX_MCP` as a developer/test override. Include the resolved source path
  in the container mount fingerprint.
- Stop baking `skybox-mcp` into the built-in image: remove the `COPY` from the
  built-in Containerfile, require only the Containerfile in image planning, and
  stop installing a copy under `/usr/share/skybox/images/default/`. Package
  `/usr/bin/skybox-mcp` as a static executable so the runtime mount works with
  arbitrary image libcs.
- Update the package version to 2.1.0, packaging checksum, README, invariants,
  and the image/session behavior specs.
- **Supersedes/narrows:** the `containerized-skybox` change's requirement that
  the built-in image contain `skybox-mcp` is narrowed so images contain
  OpenCode and toolchains while the launcher supplies the shim. The no host
  `/usr` mount rule is narrowed to allow exactly the single validated
  read-only `/usr/bin/skybox-mcp` file mount; host `/usr` directory, home, SSH,
  credential, and toolchain mounts remain forbidden. D2, D14, D17, fixed bridge
  verbs, path-identical mounts, and keep-id's accepted fail-open trade-off
  stand.

## Capabilities

### Modified Capabilities

- `agent-images`: images no longer need to contain or build with `skybox-mcp`;
  every image gets the shim through a validated single-file runtime mount.
- `container-sessions`: persistent and one-off containers include the
  read-only host shim mount and refuse an invalid source before state changes.

## Impact

- **Code:** `crates/skybox-cli/src/podman.rs` (shim resolution/validation,
  `ContainerSpec.mcp_binary`, mount fingerprint, `run_args` mount),
  `crates/skybox-cli/src/main.rs` (resolve the shim for launch and
  `skybox opencode`, construct both specs), and their unit/integration tests.
- **Packaging:** `packaging/images/default/Containerfile` (no `COPY`),
  `packaging/PKGBUILD` (static `skybox-mcp` build, no image-context copy,
  checksum refresh), version 2.1.0 in `Cargo.toml`/`Cargo.lock`.
- **Docs/specs:** `README.md`, `AGENTS.md`, `openspec/config.yaml`, and this
  change's delta specs/design. No new dependencies or host toolchain mounts.
