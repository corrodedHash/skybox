# Tasks

## 1. Runtime shim mount

- [x] 1.1 Add host `skybox-mcp` validation and resolution (`/usr/bin/skybox-mcp` default, `SKYBOX_MCP` dev/test override; regular non-symlink executable only), carry it in `ContainerSpec`, include it in `spec_fingerprint`, and emit the read-only `--volume <src>:/usr/local/bin/skybox-mcp:ro` mount for persistent and one-off containers. Verify unit tests for validation, argv, fingerprint, and standalone mounts, and integration tests for missing/non-executable shim refusing before state or container changes; run `cargo test --workspace`.
- [x] 1.2 Remove image-baked shim requirements: drop `COPY skybox-mcp` from `packaging/images/default/Containerfile`, remove the built-in context `skybox-mcp` check from `plan_image`, remove the duplicate install under `/usr/share/skybox/images/default/`, and update unit/integration tests to prove built-in/user/prebuilt images work without a context shim. Verify with `cargo test --workspace` and `cargo test -p skybox-cli --test container_sessions`.

## 2. Packaging, docs, and verification

- [x] 2.1 Build `skybox-mcp` statically in `packaging/PKGBUILD` into a separate target directory, install it only as `/usr/bin/skybox-mcp`, refresh the Containerfile checksum, bump the workspace version to 2.1.0, update `README.md`, `AGENTS.md`, `openspec/config.yaml`, and the delta specs for `agent-images` and `container-sessions`. Verify source grep finds no live image-context shim instructions and `bash -n packaging/PKGBUILD` succeeds.
- [ ] 2.2 On an Arch build host run `makepkg -f` in `packaging/` and verify `pacman -Qlp` shows `/usr/bin/skybox-mcp` and only `/usr/share/skybox/images/default/Containerfile` (no `skybox-mcp` in images/default), `file /usr/bin/skybox-mcp` reports static linkage, and `skybox --version` reports 2.1.0.
- [ ] 2.3 Live rootless-Podman acceptance with the built-in default image, a user Containerfile image whose context has no `skybox-mcp`, a prebuilt image, and a standalone `skybox opencode` one-off: inspect that `/usr/bin/skybox-mcp` is mounted read-only at `/usr/local/bin/skybox-mcp` in every container, no other `/usr` path is mounted, the MCP shim works (`skybox://exports`/MCP initialize path), and a missing/symlinked/non-executable host shim refuses before image/state/container changes.
- [ ] 2.4 Run `mise exec -- openspec validate --all --strict` and parse-check documented `nu` blocks with `nu --ide-check 100` on a host with mise/nu installed; fix any diagnostics.
