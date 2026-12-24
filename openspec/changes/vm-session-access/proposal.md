# Proposal

## Why

The disposable VM subsystem was designed for the agent to work inside the guest
over SSH while the human only runs `skybox vm up`/`down` (D7/D8/D15/D18). After
the containerized-skybox migration the session container has neither the VM SSH
config/keys nor a network path to the guest:

- `vm-xdg-layout` moved VM SSH material under host `$XDG_DATA_HOME/skybox/vm/ssh`
  and wired it into the **host user's** `~/.ssh/config`, but session containers
  mount neither host `~` nor `~/.ssh`.
- The guest SSH forward is bound to host `127.0.0.1:<port>`, which is
  unreachable from a rootless Podman session container's own loopback.
- The intended SSH client is the session container, not the host user; mutating
  the human's `~/.ssh/config` for disposable test VMs is contrary to D7's model.

## What Changes

- **BREAKING** Stop managing the host user's `~/.ssh/config`. `skybox vm up/down`
  no longer read, write, or clean up an `Include` block there; the host-facing
  config under `$XDG_DATA_HOME/skybox/vm/ssh/config` remains only as an explicit
  `ssh -F` convenience.
- **BREAKING** Retire `VM_AGENT_USER` and `VM_AGENT_HOME`; SSH/XDG files are
  always written directly as the invoking user without sudo. Keep `VM_STATE`.
- Deliver VM SSH material per session, not by globally mounting the host VM SSH
  tree: `skybox vm` renders a container-facing `container/` view under
  `$XDG_DATA_HOME/skybox/vm/ssh` with paths under `/run/skybox/vm`; each session
  launcher stages a private copy into `<session-runtime>/vm` (already mounted
  read-only at `/run/skybox`) and adds a managed
  `Include /run/skybox/vm/config` to the **session home's** `~/.ssh/config`
  (preserving session-local lines). `skybox vm up/down` refresh existing session
  runtime snapshots; unmount/delete removes them.
- Make VM ports reachable from session containers with a scoped loopback
  mapping: rootless pasta `-T,<VM_SSH_PORT>-<VM_SSH_PORT_MAX>` maps only that
  port range from container loopback to host loopback. QEMU/passt stays bound to
  host `127.0.0.1`, so the VM is not exposed to the LAN or unrelated containers;
  the range participates in the container config fingerprint.
- Update docs (`README.md`, `vm/README.md`, `AGENTS.md`), the `vm-xdg-layout`
  delta that previously required host `~/.ssh/config` integration, and the VM
  acceptance items (`acceptance-pass` 5.2/5.4 plus end-to-end coverage).

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `skybox`: VM SSH access is delivered per session into containers with scoped
  loopback reachability; host `~/.ssh/config` stays untouched; runtime exposure
  includes the explicit staged `vm/` snapshot; VM SSH owner overrides retire.

## Impact

- **Code:** `vm/src/{config,access,up,down,values}.rs`,
  `crates/skybox-cli/src/{main,podman,bridge,vm_access}.rs`,
  `crates/skybox-cli/tests/container_sessions.rs`, `nix/package.nix` (passt in
  the wrapped PATH for the pasta backend).
- **Supersedes/narrows:** supersedes `vm-xdg-layout`'s host `~/.ssh/config`
  Integration and `VM_AGENT_*` overrides; implements the container-to-VM
  bridging deferred by `containerized-skybox`/`vm-xdg-layout`. D7/D8/D15/D18's
  human-run lifecycle, per-run keys/aliases and guest boundary stand; the
  session container is the SSH client and `Host`/port routing is explicit.
- **Out of scope:** booting guests from inside the sandbox, runtime system
  package installation, host-LAN or cross-user VM exposure, and changing the
  VM image/seed/guest network beyond keeping its loopback forward.
- **No** product version or `pkgrel` bump.
