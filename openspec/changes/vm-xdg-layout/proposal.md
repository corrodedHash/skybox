# Proposal

## Why

The containerized skybox migration retired the `opencode-agent` OS account, but
`skybox-vm` still defaults `VM_AGENT_USER` to `opencode-agent` and writes SSH
files under its legacy home. On a fresh containerized install, plain
`skybox vm up` fails preflight because that account no longer exists, and its
state still lives under the legacy `$XDG_STATE_HOME/opencode-vm` and
`~/.ssh/opencode-vm` locations rather than the skybox XDG tree.

## What Changes

- **BREAKING** — Default the VM SSH owner/identity to the invoking passwd
  account instead of `opencode-agent`, so plain `skybox vm up` works with no
  environment setup. Keep `VM_AGENT_USER` and `VM_AGENT_HOME` only as explicit
  compatibility overrides, with account/group validation and safe ownership
  handling.
- **BREAKING** — Move host-only VM state (registry records, per-run original
  keys, lock, last-id) from `$XDG_STATE_HOME/opencode-vm` to
  `$XDG_STATE_HOME/skybox/vm`; preserve the explicit `VM_STATE` override.
- **BREAKING** — Move VM SSH material (copied per-run private key,
  `known_hosts`, status files, and generated SSH config) to
  `$XDG_DATA_HOME/skybox/vm/ssh`, never under the container-mounted
  `skybox/agent/` or `skybox/sessions/` trees, and stop storing keys under
  `~/.ssh/opencode-vm`. Integrate the generated config into the user's actual
  SSH through a managed `Include` block in `~/.ssh/config`, preserving
  non-managed content and cleaning it up on `down`.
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
  scope: container-to-VM bridging, automatic legacy migration/deletion, moving
  `/var/lib/opencode-vm`, and packaging/version changes.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `skybox`: adds the VM host-only XDG state/SSH layout, default invoking-user
  SSH identity, managed SSH `Include` integration, explicit overrides, and
  legacy-preservation behavior.

## Impact

- **Code:** `vm/src/config.rs` (XDG paths, passwd account resolution),
  `vm/src/access.rs` (managed Include/generated config, self-owned writes),
  `vm/src/up.rs` (preflight/summary/access paths), `vm/src/down.rs` cleanup.
- **Tests:** unit tests in `vm/src/config.rs` and `vm/src/access.rs`.
- **Docs:** `README.md` and `vm/README.md` paths, defaults, overrides, and
  legacy cleanup.
- **No** product version or `pkgrel` bump, packaging change, or
  `/var/lib/opencode-vm` layout change.
