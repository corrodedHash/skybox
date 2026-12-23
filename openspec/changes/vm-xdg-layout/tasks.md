# Tasks

## 1. Default account, XDG paths, and host-only SSH storage

- [x] 1.1 Resolve the default VM SSH owner/identity and passwd home from the current real uid, move state to `$XDG_STATE_HOME/skybox/vm` (preserving `VM_STATE`), move SSH material to `$XDG_DATA_HOME/skybox/vm/ssh`, keep `VM_AGENT_USER`/`VM_AGENT_HOME` as validated explicit overrides, and reject SSH paths inside `skybox/agent/` or `skybox/sessions/`. Verify `cargo test --manifest-path vm/Cargo.toml` covers defaults, XDG/VM_STATE overrides, explicit agent overrides, and no legacy `opencode-agent` default.
- [x] 1.2 Render generated `Host vm`/`Host vm-<id>` blocks with absolute paths into the XDG SSH config and manage a user `~/.ssh/config` Include block while preserving non-managed content and stripping legacy managed blocks. Verify unit tests assert include/paths/preservation.
- [x] 1.3 Implement direct self-owned SSH/XDG directory/file writes and cleanup (no sudo, no `install -o/-g`), with atomic same-directory temp-file replacement for self-owned files, while retaining elevated ownership handling only for explicit non-invoking owners; ensure `down` removes per-run SSH files and clears generated config/Include when no runs remain. Verify install/cleanup and dry-run tests pass.
- [x] 1.4 Extract one shared SSH-owner account/group validation routine and call it before lock acquisition/stage/libvirt/state changes in both `up` and `down`. Verify tests show nonexistent `VM_AGENT_USER` or group for both commands leave no state, lock, root/run, or SSH paths and return the owner diagnostic.

## 2. Documentation and legacy transition

- [x] 2.1 Update `README.md` and `vm/README.md` for the invoking-user default, new state/SSH paths, managed Include, explicit overrides, and legacy cleanup (`$XDG_STATE_HOME/opencode-vm`, `~/.ssh/opencode-vm`, `/var/lib/opencode-vm`), keeping nushell examples valid. Verify grep shows no stale legacy-default claims and documented `nu` blocks parse.

## 3. Verification and OpenSpec

- [x] 3.1 Run `cargo test --manifest-path vm/Cargo.toml`, `cargo test --workspace`, and `cargo fmt --check`/`cargo clippy` (where available); verify all pass.
- [x] 3.2 Validate the active change with `mise exec node -- openspec validate vm-xdg-layout --strict` (using `mise exec --` first if node is on PATH); verify it passes and record file changes in git without bumping version or `pkgrel`.

## Workflow follow-up

- Review and archive this change after verification; do not archive it in the implementation commit.
