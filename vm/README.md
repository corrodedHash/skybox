# vm/ — a disposable guest the agent can ssh into

The smallest useful version of "run the tests somewhere else": the host defines
one libvirt domain booting a pinned Debian cloud image, cloud-init creates an
`agent` user with the per-run public key, and the same key is installed in the
agent's home so the agent can run

```sh
ssh vm
```

`vm/` is a Cargo project with one binary, `vm`, and two subcommands, `up` and
`down`. Each walks a table of named stages and prints `[n/N] <stage>` plus a
timing line, so a slow or failed step is named rather than inferred from the
last command.

Nothing is shared with the host. The guest is an overlay on a read-only base
image; `vm down` undefines the domain and destroys the overlay. Edit/copy files
over `scp`/`rsync`, run whatever the project needs inside, throw it away.

## Build

`vm/` is not packaged — it is not in the PKGBUILD's `source=()` — so a build is
the whole install:

```nu
sudo pacman -S --needed rust libvirt qemu-base qemu-img cloud-image-utils passt
cargo build --release --manifest-path vm/Cargo.toml   # or: mise run vm:build
```

The binary lands at `vm/target/release/vm`. `/dev/kvm` must exist (it is
udev-created; load `kvm_amd`/`kvm_intel` if not). libvirt already ships the
account QEMU runs as (`libvirt-qemu`, a member of `kvm`); **no new user and no
group changes are needed**. The libvirt package does not enable its socket by
default (it is already on this host); if it is off on yours:

```nu
sudo systemctl enable --now libvirtd.socket
```

## Boot it

Run this as your normal user (not with `sudo`: the binary elevates only the
privileged steps, and `vm up` refuses to run as root):

```nu
./vm/target/release/vm up --dry-run   # print the exact commands and the domain XML
./vm/target/release/vm up             # or: mise run vm:up
```

First run downloads and verifies a ~325 MiB base image into
`/var/lib/opencode-vm/images`; later runs reuse it. `vm up` defines and starts
the domain `opencode-vm-<id>`, waits for ssh, then installs a copy of the
per-run key, a pinned host key, and this block in the agent's `~/.ssh/config`:

```
Host vm
    HostName 127.0.0.1
    Port 4097
    User agent
    IdentityFile ~/.ssh/opencode-vm/id_ed25519
    IdentitiesOnly yes
    StrictHostKeyChecking yes
    UserKnownHostsFile ~/.ssh/opencode-vm/known_hosts
    LogLevel ERROR
```

So the agent just runs `ssh vm`. It can copy a worktree in with

```sh
rsync -az -e ssh ./ vm:/srv/ws/
```

Useful options: `--mem 8G`, `--cpus 8`, `--disk 60G`, `--port 4098`,
`--id NAME`, `--timeout SECONDS`.

Both commands print `[n/N]` before each stage (`preflight`, `base image`,
`start domain`, `wait for ssh`, …) and a short timing line after it, so a slow
or failed step is named rather than inferred from the last command.

## Stop it

```nu
./vm/target/release/vm down              # last run
./vm/target/release/vm down <id> --keep  # keep the overlay + serial log for debugging
./vm/target/release/vm down <id> --force # skip the clean poweroff
```

The agent may also power the guest off itself (`ssh vm 'sudo poweroff'`); the
domain shuts off and the port frees. `vm down` then removes the definition and
the files, so run it from the host. A guest `sudo reboot` is fine: the domain
restarts the same overlay.

`--keep` keeps the run directory and your copy of the key. The libvirt domain is
always undefined, because a leftover definition would collide with the next run
with the same id.

## Layout

`vm/` is a normal Cargo project; `cargo build --release` produces
`vm/target/release/vm`. The earlier `rust-script` bins are gone (D9 → D10 in
`docs/decisions.md`).

| Path | What |
|---|---|
| `Cargo.toml`, `Cargo.lock` | crate metadata; the lock is committed (binary crate) |
| `src/main.rs` | config load, CLI dispatch, error reporting |
| `src/cli.rs` | clap definitions for `up` and `down` |
| `src/up.rs`, `src/down.rs` | the stage tables and their `STAGES` functions |
| `src/config.rs`, `src/values.rs` | environment/paths, id/port/size parsing, checksums |
| `src/templates.rs` | `include_str!` of `templates/` plus `@NAME@` rendering |
| `src/exec.rs`, `src/libvirt.rs`, `src/ssh.rs`, `src/ui.rs` | command plumbing, virsh, ssh, stage output |
| `templates/` | `domain.xml.in`, `user-data.in`, `meta-data.in` |

`vm/target/` is ignored. `cargo test` covers id/size parsing, the managed ssh
block, and the embedded templates.

## Boot failure worth knowing

The domain declares a `<video>` model on purpose. libvirt launches QEMU with
`-nodefaults`, so without it the guest has no VGA BIOS and GRUB's
`gfxpayload=keep` triple-faults the machine right after it prints
`Booting 'Debian GNU/Linux'` — no kernel output at all. It looks exactly like a
kernel problem and is not one; do not remove it because the guest is otherwise
headless. The serial console does not replace the VGA BIOS.

## Looking at a guest

```nu
sudo virsh list --all                      # is opencode-vm-<id> running?
sudo virsh domstate opencode-vm-<id>
sudo tail -f /var/lib/opencode-vm/runs/<id>/serial.log
```

The serial console goes to a file, not a pty, so `virsh console` is not the way
in; `serial.log` is. On a failed boot `vm up` prints its last 30 lines and stops.

## What is where

| Path | Owner | What |
|---|---|---|
| `/var/lib/opencode-vm/images/base.qcow2` | root, `0644` | pinned Debian 13 genericcloud image |
| `/var/lib/opencode-vm/runs/<id>/` | `libvirt-qemu` | overlay, seed ISO, rendered cloud-init, `domain.xml`, `serial.log` |
| `/etc/libvirt/qemu/opencode-vm-<id>.xml` | root | the defined domain (`vm down` removes it) |
| `~/.local/state/opencode-vm/keys/<id>/` | you, `0600` | your copy of the per-run key |
| `~/.ssh/opencode-vm/` (agent home) | `opencode-agent`, `0600` | the agent's copy, `known_hosts`, `status` |
| `127.0.0.1:4097` | — | guest ssh (4096 is the live `opencode-agent` service) |

## Limits (deliberate MVP cuts)

- **The agent cannot boot this itself.** Its sandbox has no `/dev/kvm` and no
  sudo, so `vm up`/`vm down` are human steps. Connecting is the agent's job.
- **QEMU runs as libvirt's role account, not as you.** A guest escape must not
  end up holding your ssh keys; that account is a `nologin` user with no home.
- **Egress is open.** The guest reaches the network through passt (needed for
  `apt`, package managers, Docker pulls). It is a disposable test box, not a
  network jail; the earlier spike's default-deny nft table is not part of this
  version.
- **No shared folder.** Files move over ssh. A virtiofs share is the next step
  if copying in/out becomes the bottleneck.
- **No persistent guest.** Every boot is a fresh overlay. Keep durable results
  in git or copy them out before `vm down`.
- **The domain is not autostarted.** A host reboot leaves the guest gone; boot
  it again with `vm up`. That is deliberate for a disposable box.
- **One guest at a time is the intended use.** `vm up` refuses a second run on
  the same ssh port; with `--port` you can run two, but `ssh vm` (and the
  agent's key) always belongs to the most recent run. `vm down` leaves that
  access alone when you stop an older run.

The longer design (relay, LLM shim, caches, a permanent unit) is in
`docs/ideas/vm-boundary.md` on the `docs/vm-prior-art` branch.
