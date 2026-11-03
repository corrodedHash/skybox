# Commitments

Work we have committed to shipping. Each item names its exit condition; **delete
the line when it is true**. A shrinking file is how you know it is being used;
git history is the record.

Anything without a test or a date is a wish, and wishes start as a question in
`docs/ideas/`, not here. Contract facts (paths, sidecar, mount mechanism) are in
`README.md`, and *why* is in `docs/decisions.md` — neither belongs here.

## `1.1.0-2` — install and acceptance pass

- [ ] Build `pkgrel 2` (`makepkg -f` in `packaging/`) and install the tarball on a
      fresh box, then:
      - unit active; `ls -l /run/opencode-agent/server.json` shows
        `opencode-agent agent-workspace` `0640`
      - `id -nG opencode-agent "$USER"` lists `agent-workspace` for both
      - `ls -ld /var/lib/opencode-agent{,/home,/coding}` → `0750`, `0700`, `0750`
- [ ] In a project: `skybox` → one sudo prompt → mounted at
      `coding/<basename>`; **idmap both directions** (an agent-side file shows the
      agent's uid:gid; a file created there is stored as you); a second `skybox`
      prints "already mounted"; a second terminal joins the same server.
- [ ] Basename collision: two projects named `rust` → the second lands at
      `coding/rust-<sha256[:8]>`, and `skybox --unmount` in each directory removes
      the right mount (D5).
- [ ] `pacman -U` over an old-layout install migrates `home` → `home/` before the
      service starts, and a re-run is a no-op.
- [ ] Reboot → `coding/` empty, `home/` intact.
- [ ] `pacman -R` → no processes, no `/etc/opencode-agent`, no sidecar; package
      dir kept (D6).

## Untested paths

- [ ] **Mount propagation.** The unit runs in its own mount namespace; a
      host-side `skybox` mount must appear in the server's. Confirm on a fresh
      install — if it does not, that is a design bug, not a mapping bug.
- [ ] **`skybox` edge cases.** Leftover empty mountpoint dirs are reused rather
      than treated as collisions; `--`/flag passthrough to `opencode`;
      `--unmount` from inside a directory that was mounted under a hashed target.

## Setup that is manual by design

- [ ] On a new install: deny-by-default `permissions` policy in
      `/var/lib/opencode-agent/home/.config/opencode/opencode.json`, and provider
      credentials via
      `sudo -u opencode-agent -H opencode auth login`. Not automated by the
      package — the policy is the guardrail and is meant to be read.

## VM MVP — a guest the agent can ssh into

- [ ] `vm-up` defines and starts the pinned image as the libvirt domain
      `opencode-vm-<id>`, and the agent runs a command over `ssh vm` against a
      fresh guest. **Blocked on `docs/ideas/vm-boot-loop.md`:** the guest
      reset-loops under libvirt's invocation while the same overlay boots under
      plain QEMU.
- [ ] `vm-down` powers the guest off, undefines the domain, removes the run dir
      and the per-run key, and removes the agent's `Host vm` block.
- [ ] No `qemu-agent` account and no `libvirt` group membership: `virsh` works
      through sudo, and QEMU runs as `libvirt-qemu`.
- [ ] `vm-up --dry-run` names missing `libvirt` / `qemu-base` / `qemu-img` /
      `cloud-image-utils` / `passt` before touching anything.
