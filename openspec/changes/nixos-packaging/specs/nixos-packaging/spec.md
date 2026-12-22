# Spec Delta

## Purpose

Define the Nix flake package for the skybox binaries and built-in image
definitions, and the NixOS module that installs it alongside rootless Podman.

## ADDED Requirements

### Requirement: Store-prefix Nix package layout

The flake SHALL expose `skybox`/`default` packages for `x86_64-linux` and
`aarch64-linux` with the version read from root `Cargo.toml`. The package MUST
compile the store output as `SKYBOX_PREFIX`; only the `skybox` wrapper MAY
extend `PATH` for runtime tools and it MUST NOT set `SKYBOX_*` path overrides.
Installed binaries and image definitions MUST be regular files.

#### Scenario: Compiled store prefix resolves paths

- **WHEN** the Nix package is built into its store output
- **THEN** `skybox` resolves `skybox-bridge`, `skybox-mcp`, `skybox-vm` when installed, and `share/skybox/images` under that output instead of `/usr`, and its wrapper only adds runtime `PATH` entries with no `SKYBOX_*` path override.

### Requirement: Static skybox-mcp and x86_64-only skybox-vm

The flake SHALL build a statically linked `skybox-mcp` and install it as a
regular file at `bin/skybox-mcp`, never via `symlinkJoin` or `buildEnv`. The
package MUST install the `default` and `arch-1` base Containerfiles under
`share/skybox/images/`. On `x86_64-linux` it MUST build the separate `vm/`
crate with its own lock as `bin/skybox-vm`; `aarch64-linux` MUST omit it.

#### Scenario: Static regular skybox-mcp

- **WHEN** the package is built
- **THEN** `bin/skybox-mcp` is a regular executable file built statically and is not a symlink.

#### Scenario: Built-in image definitions are installed

- **WHEN** the package is installed into its store output
- **THEN** `share/skybox/images/default/Containerfile` and `share/skybox/images/bases/arch-1/Containerfile` are regular files matching the packaged definitions.

#### Scenario: VM is x86_64-only

- **WHEN** the package is built for `x86_64-linux` or `aarch64-linux`
- **THEN** `bin/skybox-vm` is a regular file from the separate `vm/` crate on `x86_64-linux` and is absent on `aarch64-linux`.

### Requirement: NixOS module

The module SHALL provide `programs.skybox.enable` via `mkEnableOption` and
`programs.skybox.package` via `mkPackageOption`. When enabled it MUST install
the package in `environment.systemPackages` and set
`virtualisation.podman.enable = lib.mkDefault true`. It MUST NOT create system
services, accounts, groups, or `security.wrappers`; subordinate UID/GID ranges
remain declarative per-user configuration.

#### Scenario: Enabling installs package and Podman

- **WHEN** `programs.skybox.enable = true` is set without overriding `programs.skybox.package` or `virtualisation.podman.enable`
- **THEN** the flake `skybox` package is in `environment.systemPackages` and `virtualisation.podman.enable` is true by default, while a user can override either option.

#### Scenario: No services, accounts, wrappers, or ranges are created

- **WHEN** the module is enabled
- **THEN** it adds no system services, system accounts, groups, or `security.wrappers` entries, and users must configure their own `users.users.<name>.subUidRanges` and `subGidRanges` for rootless Podman.
