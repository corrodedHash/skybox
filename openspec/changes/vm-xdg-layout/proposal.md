# Proposal

> **Superseded in part by `vm-session-access`:** per-session SSH staging and
> container reachability are defined there. The XDG state/SSH storage,
> retired `VM_AGENT_*` owner overrides, direct invoking-user writes, and legacy
> preservation below stand.

## Why

The containerized skybox migration retired the `opencode-agent` OS account, but
`skybox-vm` still defaulted `VM_AGENT_USER` to `opencode-agent` and wrote SSH
files under its legacy home. On a fresh containerized install, plain
`skybox vm up` failed preflight because that account no longer existed, and its
state still lived under the legacy `$XDG_STATE_HOME/opencode-vm` and
`~/.ssh/opencode-vm` locations rather than the skybox XDG tree.

## What Changes

- **BREAKING** — Retire the legacy `opencode-agent` VM SSH owner/identity and
  the `VM_AGENT_USER`/`VM_AGENT_HOME` overrides; write SSH/XDG files directly as
  the invoking user without sudo.
- **BREAKING** — Move host-only VM state (registry records, per-run original
  keys, lock, last-id) from `$XDG_STATE_HOME/opencode-vm` to
  `$XDG_STATE_HOME/skybox/vm`; preserve the explicit `VM_STATE` override.
- **BREAKING** — Move VM SSH material (copied per-run private key,
  `known_hosts`, status files, and generated SSH configs) to
  `$XDG_DATA_HOME/skybox/vm/ssh`, never under the container-mounted
  `skybox/agent/` or `skybox/sessions/` trees, and stop storing keys under
  `~/.ssh/opencode-vm`. The host user's `~/.ssh/config` is never managed or
  modified.
- Write the invoking user's own SSH/XDG files directly without sudo; keep sudo
  for the privileged VM/libvirt/root paths. Keep `/var/lib/opencode-vm`
  (base image, runs, serial logs, domain XML) where it is.
- Leave legacy `$XDG_STATE_HOME/opencode-vm`, `~/.ssh/opencode-vm`,
  `/var/lib/opencode-agent`, and `/var/lib/opencode-vm` in place; document
  deliberate cleanup rather than silently migrating or deleting them.
- **Supersedes/narrows:** updates D18's state/SSH path detail to the skybox XDG
  tree while preserving multi-run independence, `Host vm-<id>`/`Host vm`
  aliases, and the lifecycle lock; removes the legacy `opencode-agent`
  account/home default. D8/D11/D15/D18's human-run VM boundary and the
  root/libvirt-owned `/var/lib/opencode-vm` privilege model stand. Out of
  scope: per-session container delivery/reachability (`vm-session-access`),
  automatic legacy migration/deletion, moving `/var/lib/opencode-vm`, and
  packaging/version changes.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `skybox`: adds the VM host-only XDG state/SSH layout, retired legacy owner
  overrides, direct invoking-user writes, and legacy-preservation behavior.

## Impact

- **Code:** `vm/src/config.rs` (XDG paths), `vm/src/access.rs` (generated
  configs, direct user writes), `vm/src/up.rs` / `vm/src/down.rs`.
- **Tests:** unit tests in `vm/src/config.rs` and `vm/src/access.rs`.
- **Docs:** `README.md` and `vm/README.md` paths, retired overrides, and legacy
  cleanup.
- **No** product version or `pkgrel` bump, or `/var/lib/opencode-vm` layout
  change.
