# vm/ — a disposable guest the agent can ssh into

The smallest useful version of "run the tests somewhere else": the host defines
one libvirt domain booting a pinned Debian cloud image, cloud-init creates an
`agent` user with the per-run public key, and the same key is installed in the
agent's home so the agent can run

```sh
ssh vm
```

The bins are Rust scripts run by `rust-script`; each has a `STAGES` table of
named stages, and the output labels each stage as it runs.

Nothing is shared with the host. The guest is an overlay on a read-only base
image; `vm-down` undefines the domain and destroys the overlay. Edit/copy files
over `scp`/`rsync`, run whatever the project needs inside, throw it away.

## One-time host setup

```nu
sudo pacman -S --needed rust rust-script libvirt qemu-base cloud-image-utils passt
```

`rust-script` runs the bins; it needs `cargo`/`rustc` from `rust` (or a
`rustup` toolchain on `PATH`). `/dev/kvm` must exist (it is udev-created; load
`kvm_amd`/`kvm_intel` if not).
libvirt already ships the account QEMU runs as (`libvirt-qemu`, a member of
`kvm`); **no new user and no group changes are needed**. The libvirt package
does not enable its socket by default (it is already on this host); if it is
off on yours:

```nu
sudo systemctl enable --now libvirtd.socket
```

## Boot it

Run this as your normal user (not with `sudo`):

```nu
./vm/bin/vm-up --dry-run   # print the exact commands and the domain XML
./vm/bin/vm-up
```

The script promotes only the privileged steps, so you get one or two sudo
prompts. `virsh` goes through sudo; you do **not** need to join the `libvirt`
group (that is root-equivalent, and unnecessary here).

First run downloads and verifies a ~325 MiB base image into
`/var/lib/opencode-vm/images`; later runs reuse it. `vm-up` defines and starts
the domain `opencode-vm-<id>`, prints the boot time, then installs a copy of the
per-run key, a pinned host key, and this block in the agent's `~/.ssh/config`:

```
Host vm
    HostName 127.0.0.1
    Port 4097
    User agent
    IdentityFile ~/.ssh/opencode-vm/id_ed25519
```

So the agent just runs `ssh vm`. It can copy a worktree in with

```sh
rsync -az -e ssh ./ vm:/srv/ws/
```

Useful options: `--mem 8G`, `--cpus 8`, `--disk 60G`, `--port 4098`,
`--id NAME`.

Both scripts print `[n/N]` before each stage (`preflight`, `base image`,
`start domain`, `wait for ssh`, …) and a short timing line after it, so a slow
or failed step is named rather than inferred from the last command.

## Stop it

```nu
./vm/bin/vm-down              # last run
./vm/bin/vm-down <id> --keep  # keep the overlay + serial log for debugging
```

The agent may also power the guest off itself (`ssh vm 'sudo poweroff'`); the
domain shuts off and the port frees. `vm-down` then removes the definition and
the files, so run it from the host. A guest `sudo reboot` is fine: the domain
restarts the same overlay.

`--keep` keeps the run directory and your copy of the key. The libvirt domain is
always undefined, because a leftover definition would collide with the next run
with the same id.

## How the bins are laid out

`vm/bin/vm-up` and `vm/bin/vm-down` are Rust scripts executed by
`rust-script`. Both `include!` `vm/lib/common.rs`, which holds the `VM_*`
configuration, command/sudo/libvirt helpers, and the template rendering. Each
bin keeps its run state in one context struct (`Up` / `Down`) and its stage
functions take `&mut` that struct; `main` walks the `STAGES` table.

`rust-script` caches a script by the script's own bytes only, so the shebang
passes `--force --debug`. That is what makes an edit to `vm/lib/common.rs` take
effect; run the scripts directly (`./vm/bin/vm-up`) rather than
`rust-script vm/bin/vm-up`.

## Looking at a guest

```nu
sudo virsh list --all                      # is opencode-vm-<id> running?
sudo virsh domstate opencode-vm-<id>
sudo tail -f /var/lib/opencode-vm/runs/<id>/serial.log
```

The serial console goes to a file, not a pty, so `virsh console` is not the way
in; `serial.log` is. On a failed boot `vm-up` prints its last 30 lines and stops.

## What is where

| Path | Owner | What |
|---|---|---|
| `/var/lib/opencode-vm/images/base.qcow2` | root, `0644` | pinned Debian 13 genericcloud image |
| `/var/lib/opencode-vm/runs/<id>/` | `libvirt-qemu` | overlay, seed ISO, rendered cloud-init, `domain.xml`, `serial.log` |
| `/etc/libvirt/qemu/opencode-vm-<id>.xml` | root | the defined domain (`vm-down` removes it) |
| `~/.local/state/opencode-vm/keys/<id>/` | you, `0600` | your copy of the per-run key |
| `~/.ssh/opencode-vm/` (agent home) | `opencode-agent`, `0600` | the agent's copy, `known_hosts`, `status` |
| `127.0.0.1:4097` | — | guest ssh (4096 is the live `opencode-agent` service) |

## Limits (deliberate MVP cuts)

- **The agent cannot boot this itself.** Its sandbox has no `/dev/kvm` and no
  sudo, so `vm-up`/`vm-down` are human steps. Connecting is the agent's job.
- **QEMU runs as libvirt's role account, not as you.** A guest escape must not
  end up holding your ssh keys; that account is a `nologin` user with no home.
- **Egress is open.** The guest reaches the network through passt (needed for
  `apt`, package managers, Docker pulls). It is a disposable test box, not a
  network jail; the earlier spike's default-deny nft table is not part of this
  version.
- **No shared folder.** Files move over ssh. A virtiofs share is the next step
  if copying in/out becomes the bottleneck.
- **No persistent guest.** Every boot is a fresh overlay. Keep durable results
  in git or copy them out before `vm-down`.
- **The domain is not autostarted.** A host reboot leaves the guest gone; boot
  it again with `vm-up`. That is deliberate for a disposable box.
- **One guest at a time is the intended use.** `vm-up` refuses a second run on
  the same ssh port; with `--port` you can run two, but `ssh vm` (and the
  agent's key) always belongs to the most recent run. `vm-down` leaves that
  access alone when you stop an older run.

The longer design (relay, LLM shim, caches, a permanent unit) is in
`docs/ideas/vm-boundary.md` on the `docs/vm-prior-art` branch.
