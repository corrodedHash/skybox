# Tasks

> **Superseded in part by `vm-session-access`:** host `~/.ssh/config`
> management, `VM_AGENT_USER`/`VM_AGENT_HOME`, and host-owner validation were
> removed. See `vm-session-access` for the active container delivery and
> reachability tasks.

## 1. Default account, XDG paths, and host-only SSH storage

- [x] 1.1 Move state to `$XDG_STATE_HOME/skybox/vm` (preserving `VM_STATE`), move SSH material to `$XDG_DATA_HOME/skybox/vm/ssh`, reject SSH paths inside `skybox/agent/` or `skybox/sessions/`, and retire the legacy `opencode-agent` default and `VM_AGENT_*` overrides. Verify `cargo test --manifest-path vm/Cargo.toml` covers default/XDG/`VM_STATE` paths and no legacy account dependence.

## 2. Documentation and legacy transition

- [x] 2.1 Update `README.md` and `vm/README.md` for the retired `VM_AGENT_*` owner overrides, new state/SSH paths, direct invoking-user writes, and legacy cleanup (`$XDG_STATE_HOME/opencode-vm`, `~/.ssh/opencode-vm`, `/var/lib/opencode-vm`), keeping nushell examples valid. Verify grep shows no stale legacy-default claims and documented `nu` blocks parse.

## 3. Verification and OpenSpec

- [x] 3.1 Run `cargo test --manifest-path vm/Cargo.toml`, `cargo test --workspace`, and `cargo fmt --check`/`cargo clippy` (where available); verify all pass.
- [x] 3.2 Validate the active change with `mise exec node -- openspec validate vm-xdg-layout --strict` (using `mise exec --` first if node is on PATH); verify it passes and record file changes in git without bumping version or `pkgrel`.

## Workflow follow-up

- Review and archive this change after verification; do not archive it in the implementation commit.
