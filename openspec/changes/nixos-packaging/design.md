# Design

## Context

The launcher resolves its companion binaries and built-in image definitions from
a compile-time `SKYBOX_PREFIX` layout (`crates/skybox-cli/src/install.rs`), and
validates the host `skybox-mcp` as a regular non-symlink executable before
mounting it into containers. The Nix package must therefore install into an
immutable store output, deep-path-free static `skybox-mcp`, and a NixOS module
must coexist with NixOS's declarative users, subuid/subgid ranges, and shadow
wrappers (`newuidmap`/`newgidmap` live under `/run/wrappers/bin`).

## Goals / Non-Goals

**Goals:**

- A flake package for `x86_64-linux` and `aarch64-linux` that builds the same
  workspace binaries, image definitions, and x86_64-only `skybox-vm` as the Arch
  package, with the product version read from `Cargo.toml`.
- Store-prefix paths compiled into the launcher with no runtime `SKYBOX_*`
  overrides; only `skybox` gets a wrapper for runtime tool `PATH` entries.
- Regular installed files (including a static regular `skybox-mcp`), never a
  symlink environment as the final output.
- A minimal NixOS module that installs the package and default-enables Podman
  without services, accounts, groups, or wrapper definitions.

**Non-Goals:**

- Building Containerfiles/OCI images with Nix or replacing Podman's lazy local
  image build flow.
- Changing the Rust crates, `packaging/PKGBUILD`, `pkgrel`, or product version.
- Defining NixOS VM/libvirt services, `gh`/SSH credentials, or user accounts.
- Committing `flake.lock`, CI Nix builds, or supporting non-Linux systems.

## Decisions

### 1. One `rustPlatform.buildRustPackage` with compiled `SKYBOX_PREFIX`

`nix/package.nix` derives the version with `builtins.fromTOML` from root
`Cargo.toml`, selects only `Cargo.toml`, `Cargo.lock`, `crates/`, and
`packaging/images/` with `lib.fileset.toSource`, and builds `skybox-cli` and
`skybox-bridge` using the root `Cargo.lock` via `cargoLock.lockFile`
(lock-based vendoring). `env.SKYBOX_PREFIX = placeholder "out"` is exported to
Rust compilation so `option_env!` embeds `$out/bin/...` and
`$out/share/skybox/images`; runtime `SKYBOX_*` overrides are not set by the
wrapper. Tests stay enabled (default `doCheck`); they are unit/fake-Podman
tests rather than host-dependent checks, and `git` is in `nativeCheckInputs`
because the container session tests create git repositories. If a Nix host
reveals a sandbox dependency, `doCheck = false` can be reconsidered for that
specific failure.

### 2. Separate static `skybox-mcp` and x86_64-only `skybox-vm`

`skybox-mcp` is built by `pkgsStatic.rustPlatform.buildRustPackage` with
`cargoBuildFlags = [ "-p" "skybox-mcp" ]`, yielding a musl-static executable.
Its check is disabled because the main workspace derivation already runs the
whole workspace test suite. The main derivation copies it into
`$out/bin/skybox-mcp` with `install -Dm755`, so it is a regular file rather than
a symlink. The standalone `vm/` crate is built on x86_64 only from its own
`vm/Cargo.lock` and a source fileset of `Cargo.toml`, `Cargo.lock`, `src/`, and
`templates/`, then copied as `$out/bin/skybox-vm`; on aarch64 it is omitted,
matching the Arch package. Built-in Containerfiles are installed under
`$out/share/skybox/images/{default,bases/arch-1}/Containerfile`.

### 3. Minimal wrapper: runtime `PATH` only

Only `$out/bin/skybox` is wrapped with `makeWrapper` to prepend
`/run/wrappers/bin` and `lib.makeBinPath [ podman git util-linux libcap ]` to
`PATH`. `skybox-bridge`, `skybox-mcp`, and `skybox-vm` stay untouched.
`pkgs.shadow` is deliberately not added: its store `newuidmap`/`newgidmap` are
not setuid/privileged and would precede or shadow NixOS's setuid/capability
wrappers in `/run/wrappers/bin`. `gh`/SSH remain optional user-provided tools.

### 4. Minimal NixOS module with declarative user ranges

`nix/module.nix` declares `programs.skybox.enable` (`lib.mkEnableOption`) and
`programs.skybox.package` (`lib.mkPackageOption`, with `default = null` and the
flake package supplied as the default by the flake's module wrapper). When
enabled it adds `cfg.package` to `environment.systemPackages` and sets
`virtualisation.podman.enable = lib.mkDefault true`. It creates no system
services, accounts, groups, or `security.wrappers`; NixOS's shadow module owns
`newuidmap`/`newgidmap` wrappers, and `users.users.<name>.subUidRanges` /
`subGidRanges` remain per-user declarative configuration, documented in the
option description and README.

## Alternatives considered

- **`symlinkJoin` / `buildEnv` as the final output**: rejected. The launcher
  rejects a symlink `skybox-mcp` source as a safety check, and `symlinkJoin`
  would also leave wrapper/companion binaries as symlinks into mixed store
  outputs. Regular-file installation via `install -Dm755` keeps the validated
  file semantics and the package self-contained. Reopen only if the launcher
  validation changes to accept symlink chains or a store-wide environment is
  explicitly required.
- **Wrapper `SKYBOX_VM`/`SKYBOX_BRIDGE`/`SKYBOX_MCP`/`SKYBOX_IMAGES_DIR`
  overrides instead of compiled `SKYBOX_PREFIX`**: rejected. Those overrides are
  developer/test hooks and would not cover direct binary invocations, tests, or
  every child process, and would duplicate the install layout in shell. The
  compiled prefix was added for exactly this packaging case. Reopen only if a
  single build must relocate at runtime without rebuilding or the install layout
  stops being compile-time.
- **Building the built-in/additional Container images with Nix**: rejected.
  Skybox's image model builds Arch-based base/default and user Containerfiles
  lazily with `podman build`, supporting user-defined contexts and prebuilt
  references; Nix cannot build arbitrary user Containerfiles/contexts or
  registry pulls in the same way, and baking images would change the product
  image contract rather than just packaging binaries. Reopen if Nix-native
  declarative image outputs become a product requirement.
- **Generating a system account/group/service (or `security.wrappers`) in the
  module**: rejected. That revives the retired OS-user/service model and
  duplicates NixOS's shadow/Podman ownership of `newuidmap`/`newgidmap`
  wrappers and system users; skybox runs rootless in the invoking user's
  namespace with per-user subordinate ranges. Reopen only if NixOS stops
  providing those wrappers or the boundary moves away from rootless Podman.
- **Deriving/duplicating a version in `flake.nix` or `package.nix`**: rejected.
  `Cargo.toml` remains the single source (D17); the version is read with
  `builtins.fromTOML`. Reopen only if the version source itself changes.

## Risks / Trade-offs

- `nix build`, `nix flake check`, and module evaluation have not been run in
  this environment because Nix is not installed. Attribute names and flake
  syntax were reviewed against nixpkgs unstable (`buildRustPackage`,
  `fileset.toSource`, `pkgsStatic`, `makeWrapper`, `mkPackageOption`), but a real
  Nix host must verify the builds and tests before relying on them.
- Static `pkgsStatic` test builds and the workspace test suite are enabled by
  default; if a Nix sandbox lacks a test dependency (for example `/bin/sh` for
  fake scripts) that is a narrow follow-up rather than a policy change.
- The module has no default package if imported directly outside the flake;
  `flake.nix` supplies `skyboxPackage`. Users importing `nix/module.nix` by path
  must provide it or use the flake module.
- NixOS Podman's own wrapper and this wrapper both add `/run/wrappers/bin`;
  duplicate PATH entries are harmless, and omitting `shadow` keeps the
  capability wrappers authoritative.
