# vm/ — a disposable guest the agent can ssh into

The smallest useful version of "run the tests somewhere else": the host defines
a libvirt domain booting a pinned Debian cloud image, cloud-init creates an
`agent` user with that run's public key, and the same key is staged into each
session's runtime directory so the **agent inside the session container** can
run

```sh
ssh vm-<id>
```

from its own shell. The human runs only the `skybox vm up`/`down` lifecycle.

`vm/` is a Cargo project with one binary, `vm`, and three subcommands, `up`,
`down` and `list`. On x86_64 the package installs the binary as
`/usr/bin/skybox-vm` and reaches it through `skybox vm …`; the direct binary
remains available for development.
The lifecycle commands walk a table of named stages grouped into four human
phases (`prepare`, `boot`, `ssh`, `access` for `up`; `prepare`, `stop`,
`access`, `cleanup` for `down`). The default view shows one live spinner line per
phase and overwrites it with a single-line `✔`/`✖` result and elapsed time;
`--verbose` shows every `[n/N] <stage>` line with timing and detailed output, so
a slow or failed step is named rather than inferred from the last command.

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
starts the domain `opencode-vm-<id>`, waits for ssh, then copies a per-run key
and pinned host key into `$XDG_DATA_HOME/skybox/vm/ssh` (default
`~/.local/share/skybox/vm/ssh`). That directory holds:

- the host-side canonical files and an opt-in host-facing `config` (for manual
  `ssh -F` use; skybox never edits your `~/.ssh/config`);
- a generated `container/config` whose `IdentityFile` and
  `UserKnownHostsFile` paths point at `/run/skybox/vm/<id>/`.

Each session container gets its own copy of the `container/` view under
`<session-runtime-dir>/vm`, mounted read-only at `/run/skybox`; the session's
own `~/.ssh/config` (inside the session home) contains a managed
`Include /run/skybox/vm/config`. `skybox vm up` and `down` refresh that staged
snapshot in every existing session runtime directory, so a running session
sees new and removed guests without mounting the host VM SSH tree.

The generated container blocks look like:

```text
Host vm-<id>
    HostName 127.0.0.1
    Port <port>
    User agent
    IdentityFile /run/skybox/vm/<id>/id_ed25519
    IdentitiesOnly yes
    StrictHostKeyChecking yes
    UserKnownHostsFile /run/skybox/vm/<id>/known_hosts
    LogLevel ERROR
```

A second `Host vm` block in the same file points at the newest guest. The
alias lowercases the id (`--id Build` becomes `vm-build`).

The guest SSH forward stays bound to host `127.0.0.1` only. Session containers
use rootless pasta's scoped forwarding (`--network=pasta:-T,<first>-<last>`)
for the configured VM port range (`VM_SSH_PORT`..`VM_SSH_PORT_MAX`, default
`4097..4197`), which maps only those container-loopback ports to host loopback
and leaves the VM unreachable from the LAN and from containers without that
mapping. Set those variables in the environment where `skybox` launches the
session container if you use custom ports; the range is part of the
container's config fingerprint and the container is recreated when it changes.

So the agent can use `ssh vm-<id>` for a specific guest and `ssh vm` for the
most recent from inside the session container. `skybox vm list` prints the
exact alias. It can copy a worktree in with

```sh
rsync -az -e ssh ./ vm-<id>:/srv/ws/
```

The ssh port defaults to the first free port from `VM_SSH_PORT` (4097), so
several guests can boot without manual coordination. Useful options:
`--mem 8G`, `--cpus 8`, `--disk 60G`, `--port 4098`, `--id NAME`,
`--timeout SECONDS`, and `--verbose`/`-v` for the full stage-by-stage view.

Both commands show `[n/N] <stage>` lines and timing only with `--verbose` (or
`-v`); the default collapsed view shows the four phases and names the exact
failing stage on error. While waiting for ssh the probe retries are shown as an
unobtrusive attempt count on the spinner line and ssh stderr is suppressed; if
boot times out the last probe stderr lines are printed with the existing boot
diagnostics. Cloud-init completion or failure is reported after ssh comes up.
`up` ends with a colored summary (run, domain, alias, ssh/rsync/stop/list
commands) and prints no "ready" line on `--dry-run`. On a non-terminal, with
`NO_COLOR` set, or with `TERM=dumb`, output is plain: no ANSI color, no spinner
animation, and no carriage-return overwrites. When a phase needs an interactive
prompt (the `sudo` password prompt), the live spinner line is cleared and paused
until the prompt exits, then resumed so the prompt and input stay visible. The
failing stage is still named in the concise red error output, and detail lines
are printed on failure or with `--verbose`.

## List them

```nu
skybox vm list          # id, alias, ssh port, libvirt state, tracked, created
skybox vm list --json
```

`list` also shows a run directory or libvirt domain that has no registry entry,
which is how guests booted by an older `skybox vm` appear (they show
`phase=untracked` in `--json`). A stopped domain is still a run until
`skybox vm down <id>` removes its files. Booting or stopping a run regenerates
the generated SSH configs and refreshes the staged snapshots in existing
session runtime directories; a pre-1.6 guest's shared `Host vm` block is
replaced in the generated config, and old managed blocks that `#58` wrote to a
host `~/.ssh/config` are left untouched for manual cleanup. Stop old runs with
`down <id>` when you are done with them.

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
and your original per-run key under `$XDG_STATE_HOME/skybox/vm/keys/`, but
removes the registry entry and the domain, because a leftover definition would
collide with the next run with the same id. `down` also removes that run's
host and container-facing directories under `$XDG_DATA_HOME/skybox/vm/ssh/`
and regenerates both SSH configs; the session runtime snapshots are refreshed,
so the stopped guest's alias disappears while other guests remain. When no
ready runs remain the host-facing config and status are removed and the
container-facing config is empty.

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
| `src/access.rs` | per-run SSH material under XDG data, container staging, session runtime refresh |
| `src/config.rs`, `src/values.rs` | environment/paths, id/port/size parsing, checksums |
| `src/templates.rs` | `include_str!` of `templates/` plus `@NAME@` rendering |
| `src/exec.rs`, `src/libvirt.rs`, `src/ssh.rs`, `src/ui.rs`, `src/ui/renderer.rs` | command plumbing, virsh, ssh, stage output and stream-aware line rendering |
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
| `$XDG_STATE_HOME/skybox/vm/keys/<id>/` | you, `0600` | your original copy of the per-run key (default `~/.local/state/skybox/vm/...`) |
| `$XDG_STATE_HOME/skybox/vm/vms/<id>.json` | you, `0600` | per-run registry: id, port, alias, phase |
| `$XDG_STATE_HOME/skybox/vm/lock` | you, `0600` | serializes `up`/`down` state changes |
| `$XDG_STATE_HOME/skybox/vm/last-id` | you, `0600` | fallback target for plain `down` |
| `$XDG_DATA_HOME/skybox/vm/ssh/<id>/` | you, `0700` | host-side copied key, `known_hosts`, `status` |
| `$XDG_DATA_HOME/skybox/vm/ssh/status` | you, `0644` | one line per ready guest |
| `$XDG_DATA_HOME/skybox/vm/ssh/config` | you, `0600` | opt-in host-facing `Host vm`/`Host vm-<id>` blocks with absolute host paths (not auto-included) |
| `$XDG_DATA_HOME/skybox/vm/ssh/container/` | you, `0700` | container-facing staging view: `config` with `/run/skybox/vm/...` paths and per-run `id_ed25519`/`known_hosts` |
| `$XDG_RUNTIME_DIR/skybox/sessions/<session-id>/vm/` | you, `0700` | per-session staged copy mounted read-only at `/run/skybox/vm`; removed on `unmount`/`delete` and refreshed on VM `up`/`down` |
| `$HOME/.ssh/config` (session home) | session agent, `0600` | managed `Include /run/skybox/vm/config` plus preserved session-local lines; **host** `~/.ssh/config` is never written |
| `127.0.0.1:4097…4197` | — | guest ssh range bound on host loopback only (4096 is not used by skybox); `--port` or `VM_SSH_PORT`/`VM_SSH_PORT_MAX` changes it and session containers map the same range via pasta `-T` |

`VM_STATE` overrides the state directory (`$XDG_STATE_HOME/skybox/vm` by
default). SSH material lives under `$XDG_DATA_HOME/skybox/vm/ssh`, never under
`$XDG_DATA_HOME/skybox/agent/` or `skybox/sessions/` (the shared/session trees
mounted into containers); the only host VM SSH files visible inside a session
are the explicit per-session staged copies under its own runtime directory.
`VM_AGENT_USER`/`VM_AGENT_HOME` are retired: SSH files are always written as the
invoking user without sudo, and the human host `~/.ssh/config` is not managed.
The host-facing `$XDG_DATA_HOME/skybox/vm/ssh/config` remains available for an
explicit `ssh -F` if you want to connect from the host.

Legacy files from older layouts are left in place (not migrated or deleted
automatically): `$XDG_STATE_HOME/opencode-vm` (default
`~/.local/state/opencode-vm`) and `~/.ssh/opencode-vm`. Managed
`opencode-vm` blocks already written to a host `~/.ssh/config` by earlier
versions are not modified; remove them manually if you do not want them. After
stopping guests (`skybox vm down --all`), remove legacy state and keys
carefully:

```nu
let state_home = (if "XDG_STATE_HOME" in $env { $env.XDG_STATE_HOME } else { $env.HOME + "/.local/state" })
rm -rf $"($state_home)/opencode-vm" $"($env.HOME)/.ssh/opencode-vm"
```

`/var/lib/opencode-vm` is still root/libvirt-owned; clean it only after
`skybox vm down --all` with `sudo rm -rf /var/lib/opencode-vm`.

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
- **Session containers need the matching port range.** The mapping is fixed
  when the session container is created (`VM_SSH_PORT`..`VM_SSH_PORT_MAX` at
  `skybox` launch, default `4097..4197`). A VM booted on an explicit `--port`
  outside that range is reachable from the host but not from an already
  configured session container until the range matches and the container is
  recreated.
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
