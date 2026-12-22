# Proposal

## Why

The Arch package layout and compile-time `SKYBOX_PREFIX` support make the
binaries relocatable, but NixOS users have no flake package or NixOS module.
The Nix package must install self-contained store outputs (including a truly
static `skybox-mcp` for arbitrary container images) without wrapper path hacks,
and the NixOS module must fit NixOS's declarative users, subuid/subgid ranges,
and Podman setup.

## What Changes

- Add a root `flake.nix` with `packages.<system>.skybox` (also `default`) and
  `packages.<system>.skybox-mcp` for `x86_64-linux` and `aarch64-linux`, plus
  `nixosModules.default` and `nixosModules.skybox`.
- Add `nix/package.nix`: derive the version from root `Cargo.toml`, build the
  workspace with `rustPlatform.buildRustPackage` and locked Cargo vendoring,
  compile the store output as `SKYBOX_PREFIX`, install regular binaries and
  built-in image definitions, wrap only `skybox` with runtime `PATH` entries,
  build `skybox-mcp` via `pkgsStatic`, and build the separate `vm/` crate as
  `skybox-vm` on x86_64 only.
- Add `nix/module.nix`: `programs.skybox.enable` and
  `programs.skybox.package` (`mkPackageOption`), installing the package and
  default-enabling `virtualisation.podman.enable`; no services, accounts,
  groups, or wrapper definitions.
- Update `README.md`, `AGENTS.md`, `openspec/config.yaml`, and add this change's
  delta spec and design.

**Supersedes/narrows:** No `Dn` decision is superseded. D17's single-version
rule is extended to the Nix packaging, which derives its version from the root
`Cargo.toml` rather than duplicating it. The runtime single-file `skybox-mcp`
shim invariant is unchanged: the package installs a static regular file and
the launcher still mounts only that file. No Arch `packaging/PKGBUILD`, version,
or `pkgrel` change is made.

**Out of scope:** Changing the sandbox boundary, container flags/mounts, bridge
verbs, or image discovery; building container images with Nix or replacing the
lazy `podman build` image flow; a `flake.lock` or CI Nix builds; NixOS services
for VMs/libvirt or credential tooling; committing a product version bump;
changing the Arch package or `pkgrel`.

## Capabilities

### New Capabilities

- `nixos-packaging`: flake package layout, static `skybox-mcp`, x86_64-only
  `skybox-vm`, compiled store-prefix paths, and the minimal NixOS module.

### Modified Capabilities

- None; existing installation, runtime shim-mount, image, bridge, and VM
  behavior is otherwise unchanged.

## Impact

- **New packaging:** `flake.nix`, `nix/package.nix`, `nix/module.nix`.
- **Docs/specs:** `README.md` (NixOS install/upgrade subsection), `AGENTS.md`,
  `openspec/config.yaml`, and this change's `specs/nixos-packaging/spec.md`,
  `design.md`, and `tasks.md`.
- **No Rust or Arch packaging changes:** no source changes under `crates/` or
  `vm/`, no `packaging/PKGBUILD` or `pkgrel` edits.
