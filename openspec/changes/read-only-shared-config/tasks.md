# Tasks

## 1. Read-only shared config mounts

- [x] 1.1 In `crates/skybox-cli/src/podman.rs`, change the shared `config/opencode/` mount to `ro`, keep the shared `opencode/auth.json` mount `rw`, remove the separate `AGENTS.md` read-only file mount and its `SharedLayer::agents_md` field/fingerprint input, and update the `podman.rs` unit tests to assert the config directory is `ro`, auth is `rw`, and no separate `AGENTS.md` mount is emitted; verify with `cargo test -p skybox-cli --lib podman` and `cargo test -p skybox-cli --lib agent`.
- [x] 1.2 In `crates/skybox-cli/src/main.rs`, remove the redundant session-home `.config/opencode/AGENTS.md` placeholder creation and the `agents_md` field from the `SharedLayer` mapping; update the fake-Podman integration tests in `crates/skybox-cli/tests/container_sessions.rs` for the read-only shared config mount, writable auth mount, and removal of the extra mount (including the standalone one-off volume count); verify with `cargo test -p skybox-cli --test container_sessions`.
- [x] 1.3 Verify existing-container recreation includes the fingerprint/mount change and preserves session state with the existing integration coverage; run `cargo test --workspace`.

## 2. Documentation and specs

- [x] 2.1 Update `README.md` shared-layer layout/mount tables, first-time setup and MCP registration instructions, containment/security wording, and remove the claim that the shared config directory is agent-writable or that `skybox opencode mcp add` edits it from a container; verify every `nu` snippet parses with `nu --ide-check 100` and no stale writable-config claims remain.
- [x] 2.2 Update the `AGENTS.md` shared-agent-layer invariant and `openspec/config.yaml` project context for read-only shared config (including global `AGENTS.md`), writable shared auth, and host-side config edits; verify no stale "config/opencode writable" wording remains in `AGENTS.md`, `openspec/config.yaml`, `README.md`, or the touched specs.
- [x] 2.3 Run `mise exec -- openspec validate read-only-shared-config --strict`, `mise exec -- openspec validate --all --strict`, and `./scripts/check-egress`; verify the change validates and no packaging/release metadata (`packaging/`, version, `pkgrel`) was touched.

## Workflow follow-up

- Tick tasks and leave the change active for review unless asked to sync/archive.
- Commit code, docs, and OpenSpec artifacts with a conventional commit subject; do not bump the product version.
