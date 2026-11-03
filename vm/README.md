# vm/ — a disposable guest the agent can ssh into

The smallest useful version of "run the tests somewhere else": the host boots
one pinned Debian cloud image under QEMU, cloud-init creates an `agent` user
with the per-run public key, and the same key is installed in the agent's home
so the agent can run

```sh
ssh vm
```

Nothing is shared with the host. The guest is an overlay on a read-only base
image; `vm-down` destroys it. Edit/copy files over `scp`/`rsync`, run whatever
the project needs inside, throw it away.

## One-time host setup

```nu
sudo pacman -S --needed qemu-base cloud-image-utils
```

`/dev/kvm` must exist (it is udev-created; load `kvm_amd`/`kvm_intel` if not).
The script runs QEMU as a dedicated `qemu-agent` system user so it can be given
the `kvm` group without adding your account to it.

## Boot it

Run this as your normal user (not with `sudo`):

```nu
./vm/bin/vm-up --dry-run   # see the exact systemd-run + QEMU command
./vm/bin/vm-up
```

First run downloads and verifies a ~325 MiB base image into
`/var/lib/opencode-vm/images`; later runs reuse it. `vm-up` prints the boot
time, then installs a copy of the per-run key, a pinned host key, and this block
in the agent's `~/.ssh/config`:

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

## Stop it

```nu
./vm/bin/vm-down            # last run
./vm/bin/vm-down <id> --keep  # keep the overlay + serial log for debugging
```

The agent may also power the guest off itself (`ssh vm 'sudo poweroff'`); QEMU
exits and the port frees. `vm-down` then does the cleanup, so run it from the
host. A guest `sudo reboot` is fine too: QEMU restarts the same overlay.

## What is where

| Path | Owner | What |
|---|---|---|
| `/var/lib/opencode-vm/images/base.qcow2` | root, `0644` | pinned Debian 13 genericcloud image |
| `/var/lib/opencode-vm/runs/<id>/` | `qemu-agent` | overlay, seed ISO, rendered cloud-init, `serial.log` |
| `~/.local/state/opencode-vm/keys/<id>/` | you, `0600` | your copy of the per-run key |
| `~/.ssh/opencode-vm/` (agent home) | `opencode-agent`, `0600` | the agent's copy, `known_hosts`, `status` |
| `127.0.0.1:4097` | — | guest ssh (4096 is the live `opencode-agent` service) |

## Limits (deliberate MVP cuts)

- **The agent cannot boot this itself.** Its sandbox has no `/dev/kvm` and no
  sudo, so `vm-up`/`vm-down` are human steps. Connecting is the agent's job.
- **Egress is open.** The guest has ordinary NAT internet access (needed for
  `apt`, package managers, Docker pulls). It is a disposable test box, not a
  network jail; the earlier spike's default-deny nft table is not part of this
  version.
- **No shared folder.** Files move over ssh. A virtiofs share is the next step
  if copying in/out becomes the bottleneck.
- **No persistent guest.** Every boot is a fresh overlay. Keep durable results
  in git or copy them out before `vm-down`.
- **One guest at a time is the intended use.** `vm-up` refuses a second run on
  the same ssh port; with `--port` you can run two, but `ssh vm` (and the
  agent's key) always belongs to the most recent run. `vm-down` leaves that
  access alone when you stop an older run.

The longer design (relay, LLM shim, caches, a permanent unit) is in
`docs/ideas/vm-boundary.md` on the `docs/vm-prior-art` branch.
