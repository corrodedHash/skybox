# vm/ — a disposable guest the agent can ssh into

The smallest useful version of "run the tests somewhere else": the host defines
a libvirt domain booting a pinned Debian cloud image, cloud-init creates an
`agent` user with that run's public key, and the same key is installed in the
agent's home so the agent can run

```sh
ssh vm-<id>
```

`vm/` is a Cargo project with one binary, `vm`, and three subcommands, `up`,
`down` and `list`. On x86_64 the package installs the binary as
`/usr/bin/skybox-vm` and reaches it through `skybox vm …`; the direct binary
remains available for development.
The lifecycle commands walk a table of named stages and print `[n/N] <stage>`
plus a timing line, so a slow or failed step is named rather than inferred from
the last command.

Nothing is shared with the host. Each guest is an overlay on a read-only base
image; `skybox vm down <id>` undefines its domain and destroys its overlay.
Edit/copy files over `scp`/`rsync`, run whatever the project needs inside,
throw it away.

## Build

The package builds `vm/` on x86_64 and installs `/usr/bin/skybox-vm`; users do
not need to build it. For development:

```nu
sudo pacman -S --needed rust libvirt qemu-base qemu-img cloud-image-utils passt
cargo build --release --manifest-path vm/Cargo.toml   # or: mise run vm:build
```

The binary lands at `vm/target/release/vm`; point the dispatcher at it with
`with-env { SKYBOX_VM: './vm/target/release/vm' } { skybox vm up }`. `/dev/kvm`
must exist (it is udev-created; load `kvm_amd`/`kvm_intel` if not). libvirt
already ships the account QEMU runs as (`libvirt-qemu`, a member of `kvm`); **no
new user and no group changes are needed**. The libvirt package does not enable its socket by
default (it is already on this host); if it is off on yours:

```nu
sudo systemctl enable --now libvirtd.socket
```

## Boot it

Run this as your normal user (not with `sudo`: the binary elevates only the
privileged steps, and `skybox vm up` refuses to run as root):

```nu
skybox vm up --dry-run   # print the exact commands and the domain XML
skybox vm up
```

For a development build, use the binary directly (or `mise run vm:up`):

```nu
./vm/target/release/vm up --dry-run
./vm/target/release/vm up
```

First run downloads and verifies a ~325 MiB base image into
`/var/lib/opencode-vm/images`; later runs reuse it. `skybox vm up` defines and
starts the domain `opencode-vm-<id>`, waits for ssh, then installs a per-run key,
a pinned host key, and a block in the agent's `~/.ssh/config`:

```
Host vm-<id>
    HostName 127.0.0.1
    Port <port>
    User agent
    IdentityFile ~/.ssh/opencode-vm/<id>/id_ed25519
    IdentitiesOnly yes
    StrictHostKeyChecking yes
    UserKnownHostsFile ~/.ssh/opencode-vm/<id>/known_hosts
    LogLevel ERROR
```

A second `Host vm` block points at the newest guest, so the agent can use
`ssh vm-<id>` for a specific one and `ssh vm` for the most recent. The alias
lowercases the id (`--id Build` becomes `vm-build`); `skybox vm list` prints the
exact alias. It can copy a worktree in with

```sh
rsync -az -e ssh ./ vm-<id>:/srv/ws/
```

The ssh port defaults to the first free port from `VM_SSH_PORT` (4097), so
several guests can boot without manual coordination. Useful options:
`--mem 8G`, `--cpus 8`, `--disk 60G`, `--port 4098`, `--id NAME`,
`--timeout SECONDS`.

Both commands print `[n/N]` before each stage (`preflight`, `base image`,
`start domain`, `wait for ssh`, …) and a short timing line after it, so a slow
or failed step is named rather than inferred from the last command.

## List them

```nu
skybox vm list          # id, alias, ssh port, libvirt state, tracked, created
skybox vm list --json
```

`list` also shows a run directory or libvirt domain that has no registry entry,
which is how guests booted by an older `skybox vm` appear (they show
`phase=untracked` in `--json`). A stopped domain is still a run until
`skybox vm down <id>` removes its files. Booting a new run regenerates the
managed ssh config, so a pre-1.6 guest's shared `Host vm` block is replaced;
stop it with `down <id>` when you are done with it.

## Stop it

```nu
skybox vm down              # only when exactly one run exists
skybox vm down <id>         # one guest
skybox vm down --all        # every guest it can find
skybox vm down <id> --keep  # keep the overlay + serial log for debugging
skybox vm down <id> --force # skip the clean poweroff
```

With more than one run, `skybox vm down` refuses and names the IDs; stopping the
newest by accident would orphan the others. `--keep` keeps that run directory
and your copy of the key, but removes the registry entry and the domain, because
a leftover definition would collide with the next run with the same id.

The development binary takes the same arguments (`./vm/target/release/vm down …`
or `mise run vm:down`).

The agent may also power a guest off itself (`ssh vm-<id> 'sudo poweroff'`); the
domain shuts off and the port frees. `skybox vm down <id>` then removes the
definition and the files, so run it from the host. A guest `sudo reboot` is
fine: the domain restarts the same overlay.

## Layout

`vm/` is a normal Cargo project outside the root workspace; `cargo build
--release` produces `vm/target/release/vm`. The package installs it as
`/usr/bin/skybox-vm`, and `crates/skybox-cli/src/main.rs` dispatches `skybox vm`
to it. The earlier `rust-script` bins are gone (D9 → D10 → D15 in
`openspec/changes/archive/0000-baseline/decisions.md`).

| Path | What |
|---|---|
| `Cargo.toml`, `Cargo.lock` | crate metadata; the lock is committed (binary crate) |
| `src/main.rs` | config load, CLI dispatch, error reporting |
| `src/cli.rs` | clap definitions for `up`, `down` and `list` |
| `src/up.rs`, `src/down.rs`, `src/list.rs` | the stage tables, shutdown, and the run table |
| `src/state.rs` | per-run records, the state lock, port allocation, legacy discovery |
| `src/access.rs` | per-run agent key/known_hosts and the managed ssh config |
| `src/config.rs`, `src/values.rs` | environment/paths, id/port/size parsing, checksums |
| `src/templates.rs` | `include_str!` of `templates/` plus `@NAME@` rendering |
| `src/exec.rs`, `src/libvirt.rs`, `src/ssh.rs`, `src/ui.rs` | command plumbing, virsh, ssh, stage output |
| `templates/` | `domain.xml.in`, `user-data.in`, `meta-data.in` |

`vm/target/` is ignored. `cargo test` covers id/size parsing, the state
registry and port allocator, the per-run ssh blocks, and the embedded templates.

## Boot failure worth knowing

The domain declares a `<video>` model on purpose. libvirt launches QEMU with
`-nodefaults`, so without it the guest has no VGA BIOS and GRUB's
`gfxpayload=keep` triple-faults the machine right after it prints
`Booting 'Debian GNU/Linux'` — no kernel output at all. It looks exactly like a
kernel problem and is not one; do not remove it because the guest is otherwise
headless. The serial console does not replace the VGA BIOS.

## Looking at a guest

```nu
skybox vm list                             # id, alias, port, state
sudo virsh list --all                      # is opencode-vm-<id> running?
sudo virsh domstate opencode-vm-<id>
sudo tail -f /var/lib/opencode-vm/runs/<id>/serial.log
```

The serial console goes to a file, not a pty, so `virsh console` is not the way
in; `serial.log` is. On a failed boot `skybox vm up` prints its last 30 lines and
stops.

## What is where

| Path | Owner | What |
|---|---|---|
| `/var/lib/opencode-vm/images/base.qcow2` | root, `0644` | pinned Debian 13 genericcloud image |
| `/var/lib/opencode-vm/runs/<id>/` | `libvirt-qemu` | overlay, seed ISO, rendered cloud-init, `domain.xml`, `serial.log` |
| `/etc/libvirt/qemu/opencode-vm-<id>.xml` | root | the defined domain (`skybox vm down <id>` removes it) |
| `~/.local/state/opencode-vm/keys/<id>/` | you, `0600` | your copy of the per-run key |
| `~/.local/state/opencode-vm/vms/<id>.json` | you, `0600` | per-run registry: id, port, alias, phase |
| `~/.local/state/opencode-vm/lock` | you, `0600` | serializes `up`/`down` state changes |
| `<VM_AGENT_HOME>/.ssh/opencode-vm/<id>/` | `VM_AGENT_USER`, `0700` | that guest's key, `known_hosts`, `status` (defaults to the legacy `opencode-agent` home) |
| `<VM_AGENT_HOME>/.ssh/opencode-vm/status` | `VM_AGENT_USER`, `0644` | one line per ready guest |
| `127.0.0.1:4097…4197` | — | guest ssh range (4096 is not used by skybox); `--port` or `VM_SSH_PORT`/`VM_SSH_PORT_MAX` changes it |

The VM subsystem is unchanged by the containerized session model: it still
provisions its SSH files for `VM_AGENT_USER` / `VM_AGENT_HOME` (defaulting to
the legacy `opencode-agent` account and home). Bridging containers to guests
is deferred; on a fresh containerized install, set `VM_AGENT_USER` (and
`VM_AGENT_HOME` if needed) or keep that legacy account if you use `skybox vm`.

## Limits (deliberate MVP cuts)

- **The agent cannot boot this itself.** Its sandbox has no `/dev/kvm` and no
  sudo, so `skybox vm up`/`down` are human steps. Connecting is the agent's job.
- **QEMU runs as libvirt's role account, not as you.** A guest escape must not
  end up holding your ssh keys; that account is a `nologin` user with no home.
- **Egress is open.** The guest reaches the network through passt (needed for
  `apt`, package managers, Docker pulls). It is a disposable test box, not a
  network jail; the earlier spike's default-deny nft table is not part of this
  version.
- **No shared folder.** Files move over ssh. A virtiofs share is the next step
  if copying in/out becomes the bottleneck.
- **No persistent guest.** Every boot is a fresh overlay. Keep durable results
  in git or copy them out before `skybox vm down <id>`.
- **The domain is not autostarted.** A host reboot leaves the guest gone; boot
  it again with `skybox vm up`. That is deliberate for a disposable box.
- **Several guests, one lifecycle lock.** `up` and `down` serialize so two
  commands cannot lose each other's registry or ssh-config changes; the guests
  themselves run concurrently. Each has its own key and `Host vm-<id>` alias.
  `Host vm` is only a convenience for the newest guest; stop a specific one by
  ID or use `skybox vm down --all`.
- **Resource limits are per guest.** `memtune` caps each domain, but nothing
  sums the guests; running four 8G guests on a 16G host is your call.
- **`down` needs an explicit target when several exist.** With one run, plain
  `skybox vm down` still works; with more, it names the IDs instead of guessing.

The longer design (relay, LLM shim, caches, a permanent unit) is in
`docs/ideas/vm-boundary.md` on the `docs/vm-prior-art` branch (pre-migration
history).
