# Design

> **Superseded in part by `vm-session-access`:** the host `~/.ssh/config`
> Include and `VM_AGENT_USER`/`VM_AGENT_HOME` override details below are
> historical; the active behavior is host-SSH-untouched XDG storage plus
> per-session staged delivery and scoped loopback mapping in
> `vm-session-access`.

## Context

See `proposal.md` for motivation. `vm/src/config.rs` resolved
`VM_AGENT_USER`/`VM_AGENT_HOME` with legacy `opencode-agent` and
`/var/lib/opencode-agent/home` defaults, placed state under
`$XDG_STATE_HOME/opencode-vm`, and stored SSH files under
`<VM_AGENT_HOME>/.ssh/opencode-vm`. `vm/src/access.rs` wrote those files via
`sudo install -o/-g`, rendered relative `~/...` paths when possible, and wrote
the generated `Host` blocks directly into `<VM_AGENT_HOME>/.ssh/config`.
`/var/lib/opencode-vm` remains a root/`libvirt-qemu` area for base images,
run overlays, serial logs, and domain XML.

## Goals / Non-Goals

**Goals:**

- Plain `skybox vm up` works for the invoking user with no legacy OS account
  and no VM-specific environment variables.
- Host-only VM state and SSH material follow the skybox XDG layout, and SSH
  material is never inside container-mounted `skybox/agent/` or
  `skybox/sessions/`.
- The invoking user's actual SSH resolves `vm` and `vm-<id>`, non-managed
  `~/.ssh/config` content is preserved, and teardown cleans managed entries.
- Default-path SSH/XDG writes stay direct user-owned operations; sudo remains
  only for privileged VM/libvirt/root work.
- Legacy directories stay untouched for deliberate cleanup.

**Non-Goals:**

- Moving `/var/lib/opencode-vm` or changing the libvirt/root privilege model.
- Automatic migration/deletion of legacy `opencode-vm` state or SSH key
  directories.
- Bridging session containers to VMs or changing VM network/guest behavior.
- Changing multi-run aliases, port allocation, lock semantics, or packaging.

## Decisions

### 1. Default account resolution and explicit compatibility overrides

Resolve the default SSH owner/identity from the current real uid via the
passwd database (`getent passwd <uid>`, including the account's primary group
and passwd home). Keep `VM_AGENT_USER` and `VM_AGENT_HOME` as explicit
overrides: a named user is resolved for group/home, and an explicit home wins
for the managed `~/.ssh/config` target. If an override names a missing account
or group, preflight fails before any state or file changes. This avoids
silently retaining the retired `opencode-agent` default while keeping a safe,
validated compatibility path. Removing the override variables entirely was
rejected because explicit cross-account provisioning still works and can be
validated; making them silent fallbacks was rejected because it would hide
typos.

### 2. Split host-only state and SSH material across XDG state/data

State (registry, original per-run keys, lock, last-id) moves to
`$XDG_STATE_HOME/skybox/vm` while preserving the explicit `VM_STATE` override.
SSH material (copied per-run key, `known_hosts`, status files, generated
config) moves to `$XDG_DATA_HOME/skybox/vm/ssh`. The two roots have different
consumers: state is launcher/host bookkeeping; SSH material is read by the
user's SSH client. The SSH path is derived only from XDG data home (no
independent path override), so it is structurally outside the sibling
container-mounted `skybox/agent/` and `skybox/sessions/` trees; tests assert
the derivation. Storing keys under `~/.ssh/opencode-vm` was rejected because it
scattered keys outside the skybox XDG layout and was the source of the legacy
account coupling.

### 3. Managed Include with absolute paths and top-of-file placement

Generate all `Host vm` and `Host vm-<id>` blocks in
`$XDG_DATA_HOME/skybox/vm/ssh/config` with absolute `IdentityFile` and
`UserKnownHostsFile` paths, and manage one Include block at the top of
`~/.ssh/config`. SSH `~` expands from the passwd home, not an override home, so
absolute paths make `VM_AGENT_HOME` and custom XDG homes work and avoid any
`~` ambiguity. Placing the Include first gives the VM blocks precedence over
generic user defaults (SSH keeps the first obtained value), while existing
non-managed lines are preserved. `strip_managed` removes both legacy
`# >>> opencode-vm…` Host blocks and the managed Include before rebuilding, so
upgrades cannot leave a stale `Host vm-<id>` shadowing the include. On `down`,
re-rendering removes the only run's blocks; when no ready runs remain, the
generated config and Include are removed, restoring non-managed content.

Alternatives considered: writing managed `Host` blocks directly into
`~/.ssh/config` with absolute paths (rejected because the requirement places
the generated config under the XDG SSH directory and direct blocks mutate more
of the user's config); relative `~` paths (rejected because SSH ignores
`VM_AGENT_HOME` when expanding `~`); symlinking `~/.ssh/config` (rejected
because it would replace, not preserve, an existing user config).

### 4. Direct self-owned writes, elevated only for explicit other owners

When the SSH owner is the invoking user (the default), create the XDG data and
`~/.ssh` directories directly with `0700` and write/copy files with
`0600`/`0644` modes through a same-directory temporary file that is renamed
into place (atomic replace, preserving required mode and invoking-user
ownership). No `install -o/-g` for a legacy account and no sudo are involved.
A small internal owner/filesystem abstraction centralizes the self-owned
direct operations and the elevated branches. Elevated `install -o/-g` and `rm`
paths are used only when `VM_AGENT_USER` explicitly names a different account,
after a shared owner-validation routine checks the passwd account and, for
non-self owners, the group. Both `up` and `down` call that shared validation
before acquiring the state lock, running stages, calling libvirt, or creating
any state/SSH files, so a bad override fails without side effects.

### 5. Legacy transition without destructive migration

Legacy `$XDG_STATE_HOME/opencode-vm`, `~/.ssh/opencode-vm`,
`/var/lib/opencode-agent`, and `/var/lib/opencode-vm` are left untouched. The
new driver does not read or move the old registry or keys; `list` still
discovers run directories and libvirt domains under `/var/lib/opencode-vm`, so
existing guests remain visible/targetable, and old managed blocks in
`~/.ssh/config` are safely replaced by the new Include. Documentation gives
explicit cleanup commands after `skybox vm down --all`. Automatic migration
was rejected as destructive/ambiguous (old keys may belong to still-running
guests or another account), and automatic deletion violates project legacy-data
policy.

## Risks / Trade-offs

- [Old registry/keys under `$XDG_STATE_HOME/opencode-vm` are no longer read by
  the new driver] → Existing guests remain discoverable from run dirs/libvirt,
  clean poweroff may fall back to destroy because the old key path differs, and
  docs tell users to clean old state manually after stopping guests.
- [Managed Include relies on OpenSSH Include support] → Modern OpenSSH (7.6+)
  on Arch/NixOS supports Include; the target hosts ship it. Reopen if an older
  SSH client must be supported, then fall back to managed absolute-path Host
  blocks directly in `~/.ssh/config`.
- [`strip_managed` rewrites newline normalization of the user's config] →
  Preserves all non-managed lines and existing behavior; only managed marker
  blocks are removed.
- [`VM_AGENT_HOME` pointing at another account's home may be unreadable or
  require elevated writes] → Only used as an explicit override; preflight
  validates the account/group and elevated `install` is used for non-self
  owners.
