# Tasks

## 1. Image discovery and base-profile declarations

- [x] 1.1 Add `$XDG_CONFIG_HOME/skybox/images/` resolution to `Paths` and strict directory discovery to `Config` (immediate directories only, valid non-reserved names, readable regular `Containerfile`, errors for stray entries, duplicate config/discovery names), while keeping the `images` config map; verify with `config.rs` unit tests covering discovery, coexistence, stray entries, invalid/reserved names, duplicates, and missing config with discovery.
- [x] 1.2 Add typed base-profile parsing for the leading `# skybox-base: <profile>` comment block (`arch-1` built-in), separate image definitions/discovery/planning from config and podman lifecycle into `images.rs`, and resolve the validated profile once during image planning; verify unit tests cover valid, missing, repeated, empty, unknown, post-instruction directives, standalone images, and one-pass planning.
- [x] 1.3 Update `Config::load` validation ordering so `default_image`/`projects` may reference discovered images, and document directory discovery plus the comment directive in `README.md` config image section; verify `cargo test -p skybox-cli config` passes and documented examples parse.

## 2. Base-profile builds, cache-aware rebuilds, and image identity

- [x] 2.1 Plan local images once in `images.rs` with typed `LocalBuildPlan`/`BaseProfilePlan`: validate base context `Containerfile` (no baked `skybox-mcp`), build base with tag `localhost/skybox-base/<profile>:<version>`, inject `--build-arg SKYBOX_BASE=...` when a Containerfile declares a profile, and build standalone Containerfiles without a profile; verify unit tests assert the generated plans and missing base context errors.
- [x] 2.2 Change local build preparation to always invoke `podman build` (no tag-exists skip) while retaining `image_exists`/pull behavior for prebuilt images; verify image unit tests and the fake-Podman integration test assert repeated builds and base build ordering.
- [x] 2.3 Resolve prepared image identity with `podman image inspect --format '{{.Id}}' <ref>` after build/pull, carry one typed `PreparedImage` in `ContainerSpec`, and include reference/id in the `skybox.config` spec fingerprint so rebuilt tags recreate containers; update fake-Podman support and verify integration tests cover changed image identity recreating the container with state preserved.
- [x] 2.4 Add/update end-to-end integration tests for a discovered image directory and an extending Containerfile (base build first, `--build-arg SKYBOX_BASE`, context equals image directory); verify `cargo test -p skybox-cli --test container_sessions` passes.

## 3. Built-in definitions, packaging, and version bump

- [x] 3.1 Split packaging images into `packaging/images/bases/arch-1/Containerfile` (agent user, dirs, OpenCode; no `skybox-mcp`) and `packaging/images/default/Containerfile` (`# skybox-base: arch-1`, `ARG/FROM ${SKYBOX_BASE}`, default `github-cli`/`ripgrep` extras and trailing manual-run defaults); verify `builtin_containerfiles_split_base_profile_and_default_extensions` covers both files and passes.
- [x] 3.2 Update `packaging/PKGBUILD` source/symlink layout and install paths for `/usr/share/skybox/images/bases/arch-1/Containerfile` and `/usr/share/skybox/images/default/Containerfile` (keeping `/usr/bin/skybox-mcp` as a runtime bind mount), refresh checksums, and bump the product version to `2.2.0` with `pkgrel=1`; verify `cargo metadata --no-deps --format-version 1` reports 2.2.0 and PKGBUILD sha256 entries match `sha256sum` of the packaged Containerfiles.
- [x] 3.3 Update `README.md` image/configuration/packaging/release sections and the `AGENTS.md` image invariant line for discovery, base profiles, build-arg extension, always-build cache behavior, and installed paths; verify all documented `nu` blocks parse with `nu --ide-check 100 <file>` diagnostics clean and no stale 2.1.0/2.0.0 tag/workflow references remain.

## 4. Integration verification

- [x] 4.1 Run full `cargo test --workspace`, `cargo test --manifest-path vm/Cargo.toml`, and `./scripts/check-egress`; verify all pass.
- [x] 4.2 Run `mise exec -- openspec validate --all --strict` (or `openspec validate --all --strict` with mise active); verify the new change and existing changes/specs validate without errors.

## Workflow follow-up

- Review and archive the change after implementation and verification are complete; sync delta specs and tick tasks first.
- Commit and tag manually with the release note in the commit message.
