# Proposal

## Why

Custom image Containerfiles currently repeat almost all of the built-in agent
recipe (OpenCode, uid/gid 1000, home placeholders) and are only
built lazily when their version-tagged local image is missing, so edits to
them are silently ignored. Moving the default OS or changing image scaffolding
would force every custom definition to change too, and registering every
definition in `config.json` adds a second source of truth.

## What Changes

- Add built-in **base profiles** (`arch-1` initially) shipped as internal base
  images containing the skybox agent contract (OS userland, OpenCode, uid/gid
  1000, and home mount-target placeholders; `skybox-mcp` remains launcher
  bind-mounted at runtime, not baked). The built-in `default` image becomes a
  thin layer on the same base.
- Let a user Containerfile declare its required base profile with a single
  explicit comment directive (`# skybox-base: <profile>`) in its leading
  comment block. Skybox validates the profile, prepares the corresponding base
  image first, and injects the resolved image reference through the standard
  `SKYBOX_BASE` build arg (`ARG SKYBOX_BASE` / `FROM ${SKYBOX_BASE}`). A
  Containerfile without the directive remains a standalone full Dockerfile and
  gets no injected base.
- Discover user images from `$XDG_CONFIG_HOME/skybox/images/<name>/`, where
  each immediate directory is an image whose name is the directory name, whose
  definition is `<dir>/Containerfile`, and whose build context is `<dir>`.
  Discovery is strict: unexpected files, invalid/reserved names, and
  directories without a readable `Containerfile` are errors; conflicts with
  config-defined images are errors.
- Keep the existing `images` map in `config.json` supported alongside
  discovery (prebuilt references and explicit Containerfile/context pairs).
- Always invoke `podman build` for local Containerfile images (built-in,
  base-profile, and user-defined) and rely on Podman's content-aware layer
  cache instead of skipping whenever the local version tag exists. Track the
  prepared image identity so a rebuilt tag recreates existing session
  containers while preserving state.
- Split the shipped Arch definition into the `base-arch-1` context and the
  `default` context, and update packaging, tests, README, and invariants.

## Capabilities

### New Capabilities

- `agent-images`: built-in base profiles and directive-selected base extension
  for user Containerfiles, strict conventional directory discovery alongside
  config registration, and cache-aware local image builds that detect
  Containerfile/context/base changes.

### Modified Capabilities

- None.

## Impact

- **Code:** `crates/skybox-cli` (`config.rs` discovery/validation, `podman.rs`
  base-profile planning/builds and changed-image container recreation, image
  planning call sites), `crates/skybox-cli/tests/container_sessions.rs`.
- **Packaging:** `packaging/PKGBUILD` installs `bases/arch-1` and `default`
  image definitions; add `packaging/images/bases/arch-1/Containerfile`, keep
  `skybox-mcp` as a runtime bind mount (no image-context copy), update
  checksums, and bump the product version for the behavior change.
- **Docs/specs:** `README.md`, `AGENTS.md` invariant wording, this change's
  `design.md`/`tasks.md`, and the `agent-images` delta spec.
- **Decisions:** extends the containerized-skybox and runtime-skybox-mcp-mount
  image model; preserves D14 (no egress dependency in the CLI), no host
  toolchain mounts, and no baked credentials. Out of scope: additional base
  profiles such as Debian, a
  declarative package-list image syntax, registry distribution, and
  skybox-side context fingerprint caching (after the first change, Podman's
  layer cache owns rebuild detection).
