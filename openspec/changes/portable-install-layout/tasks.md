# Tasks

## 1. Install layout abstraction

- [x] 1.1 Add `crates/skybox-cli/src/install.rs` with `InstallLayout` derived from `SKYBOX_PREFIX` at compile time (empty/unset defaults to `/usr`), pure `from_prefix` path derivation for `$prefix/bin/{skybox,skybox-bridge,skybox-mcp,skybox-vm}` and `$prefix/share/skybox/images`, and unit tests for `/usr` and a store-like custom prefix. Verify with `cargo test -p skybox-cli install`.
- [x] 1.2 Replace the hardcoded `/usr` defaults in `main.rs`, `bridge.rs`, `podman.rs`, and `images.rs` with the layout while keeping `SKYBOX_VM`, `SKYBOX_BRIDGE`, `SKYBOX_MCP`, and `SKYBOX_IMAGES_DIR` runtime overrides and validation semantics unchanged; update unit tests to compare against the layout helper and verify override behavior. Verify with `cargo test --workspace`.
- [x] 1.3 Update `README.md`, `AGENTS.md`, and `openspec/config.yaml` for the default `/usr` prefix, build-time `SKYBOX_PREFIX`, and prefix-neutral single-file shim mount; add the `installation` delta spec and design. Verify with a grep for stale default bindings and a prefix build test.

## 2. Verification

- [x] 2.1 Run `cargo test --workspace` and `cargo test --manifest-path vm/Cargo.toml`; verify all tests pass with the default `/usr` prefix.
- [x] 2.2 Run `SKYBOX_PREFIX=/nix/store/test-skybox cargo test --workspace` with a separate target directory; verify layout and default-path tests pass under the custom compiled prefix.
- [x] 2.3 Run `PATH="$HOME/.local/share/mise/installs/node/22.24.0/bin:$PATH" mise exec -- openspec validate portable-install-layout --strict`; verify this change validates without warnings. (Full `--all --strict` still reports pre-existing long-requirement warnings in `image-discovery-base-profiles` and `runtime-skybox-mcp-mount`.)
