# Design

## Context

See `proposal.md` for motivation and `vm-xdg-layout/design.md` for the retired
`VM_AGENT_*`/host-config history. `vm/src/access.rs` renders per-run SSH blocks;
`vm/templates/domain.xml.in` keeps libvirt/passt forwarding bound to host
`127.0.0.1:<port>`. `crates/skybox-cli/src/podman.rs` builds the container argv
and mounts only the canonical project, session data, shared agent layer, MCP
shim, and the per-session runtime directory mounted read-only at `/run/skybox`.
`crates/skybox-cli/src/main.rs` creates that runtime directory before the
container starts. Rootless Podman uses pasta as the default rootless network
backend on supported hosts; pasta's `-T` option forwards specific target-to-host
loopback ports, unlike `--map-host-loopback` which maps the whole loopback.

## Goals / Non-Goals

**Goals:**

- The human runs only `skybox vm up`/`down`/`list`; the session container's
  agent can `ssh vm` and `ssh vm-<id>` with the per-run isolated keys.
- Host `~/.ssh/config` is never written; no host home, host SSH tree, VM state,
  or VM canonical SSH tree is mounted.
- VM SSH material is staged deliberately per session into the existing
  read-only runtime mount; VM `up`/`down` refresh existing sessions.
- The guest remains reachable only through host loopback and an explicit
  session-scoped pasta `-T` range; no LAN/other-network exposure.
- Retain direct invoking-user writes (no sudo), legacy preservation, per-run
  aliases, `Host vm` newest semantics, and human-run lifecycle.

**Non-Goals:**

- Running VM `up`/`down` from the sandbox, moving `/var/lib/opencode-vm`, or
  changing guest egress/image/cloud-init.
- A daemon/relay process, a new bridge capability verb, or `--network=host`.
- Automatic deletion of legacy host `~/.ssh/config` blocks written by earlier
  versions.

## Decisions

### 1. Per-session staged snapshot under the existing runtime mount

Keep canonical VM SSH material host-only under
`$XDG_DATA_HOME/skybox/vm/ssh`: host per-run files and host `config`, plus a
generated `container/` view (`config` with `/run/skybox/vm` paths and per-run
`id_ed25519`/`known_hosts`). The session launcher copies `container/` into
`<session-runtime>/vm` and `skybox vm up/down` refresh every existing session
runtime `vm/` directory. `/run/skybox` is already mounted read-only, so no new
host mount or daemon is needed. Staged files are `0700` dirs / `0600` files,
owned by the invoking user.

Alternatives rejected: globally mounting `$XDG_DATA_HOME/skybox/vm/ssh` (violates
the no host-SSH-tree mount boundary and exposes host canonical files); writing
into each session's persistent `home/.ssh` keys/config directly (duplicates
secrets and makes lifecycle cleanup/refresh fragile; the runtime dir is already
the ephemeral read-only exposure surface); host-side ssh-agent/capability relay
(adds a protocol/daemon and breaks the direct ssh/scp workflow).

### 2. Session-home Include, never host `~/.ssh/config`

The launcher manages `Include /run/skybox/vm/config` in the session home's
`.ssh/config` (inside the mounted session data; non-managed lines preserved).
The host `~/.ssh/config` is untouched; `$XDG_DATA_HOME/skybox/vm/ssh/config`
remains an opt-in host-facing file for `ssh -F`. Missing Include targets are
ignored by OpenSSH, so a session without staged VMs still runs `ssh` normally.
Legacy managed blocks already in a host config are left for manual cleanup.

Alternatives rejected: continuing the host managed Include (wrong client and
mutates human config); image-only `/etc/ssh/ssh_config.d` drop-in (cannot know
dynamic session paths without image changes and prebuilt-image compatibility
issues); setting `GIT_SSH_COMMAND`/requiring `-F` manually (does not make plain
`ssh vm` work).

### 3. Scoped reachability via rootless pasta `-T` for the VM port range

The container argv includes
`--network=pasta:-T,<VM_SSH_PORT>-<VM_SSH_PORT_MAX>` (default `4097-4197`, the
configured VM port range also included in the container fingerprint). Pasta
forwards only container-loopback connections to those ports to host loopback,
where passt/QEMU listens on `127.0.0.1`. The generated config keeps
`HostName 127.0.0.1`, so the same per-run ssh blocks work in the container and
in host opt-in `ssh -F`.

Alternatives rejected: `--network=host` (removes the network namespace);
pasta `--map-host-loopback`/`--map-gw` or slirp `allow_host_loopback` (exposes
all host loopback services, not just the VM range); binding QEMU/passt to
`0.0.0.0` or a host interface (LAN exposure); a host-side relay/daemon (extra
process/socket lifecycle beyond the launcher and VM CLI). Trade-off: the
mapping range is fixed at session container creation; custom VM ports require
setting the same range in the environment before launching/recreating the
session (documented in `vm/README.md`).

### 4. Invoking-user-owned writes and retired overrides

All VM SSH/state writes are direct user-owned operations; no sudo is needed for
SSH files. `VM_AGENT_USER`/`VM_AGENT_HOME` existed only to choose the host
config owner/home and are removed. `VM_STATE` remains the state override.

### 5. Lifecycle refresh and cleanup

`skybox vm up` installs the host and container per-run files, regenerates both
configs, and refreshes all existing session runtime snapshots; `down` removes
that run's host/container files, regenerates configs (empty container config
when no ready runs remain), and refreshes sessions. Staging is atomic per
session (temp dir + rename inside the runtime dir) and best-effort with a
warning for a broken session so one session cannot block VM lifecycle.
`skybox unmount`/`session delete` remove the staged `vm/` snapshot and runtime
dir.

## Risks / Trade-offs

- [Pasta backend/version requirement] → Supported Arch/Nix hosts use rootless
  Podman with pasta; add `passt` to the Nix wrapper PATH and document the
  prerequisite. Reopen if a supported host uses slirp4netns only.
- [Port range mismatch for custom `--port`/env] → Documented; changing the
  range in the session's environment changes the container fingerprint and
  recreates it.
- [Host loopback services in the mapped port range are reachable by the
  container] → Range is the VM-owned ssh range; VM allocation refuses ports
  already in use, and unrelated host services outside that range are not
  exposed. Reopen if a dedicated per-VM range/port relay is needed.
- [Guest key copies duplicate inside runtime dirs] → `0700/0600`, owned by the
  invoking user, read-only in the container, removed on unmount/delete and
  refreshed/cleared on VM teardown.
