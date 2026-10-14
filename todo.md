# Todo — opencode-skybox, packaged (on-demand idmapped mounts, no /srv)

Goal: run the OpenCode server for `opencode-agent` as a **systemd service** in
its private home, expose projects to it **on demand** through the `skybox`
command: skybox mounts the current directory into the agent's coding root with a
**kernel idmapped bind mount** (the only time sudo is needed), then connects. No
shared workspace directory, no `/srv`, no bindfs/FUSE, no AUR dependency, no
`/etc/fuse.conf` changes, no persisted mounts, no changes to the user's projects
or home — and the client works from any shell (POSIX sh, no nushell config
edits).

Contract between client and server:

| Item | Value |
|---|---|
| Sidecar | `/run/opencode-agent/server.json` → `{"url","password","projects_root"}` |
| Sidecar owner/mode | `opencode-agent:agent-workspace`, `0640` — the group lets the human read the password and traverse the package dir to the coding root |
| Password source of truth | `/etc/opencode-agent/password` → `OPENCODE_SERVER_PASSWORD=...` (root:root `0600`) |
| Projects root (agent side) | `/var/lib/opencode-agent/coding` (disk-backed package dir, flushed at every boot by a tmpfiles.d `D` entry) — mount targets live under here; it is `0750 opencode-agent:agent-workspace` under a `0750` package dir, so both the human and the agent can traverse it. It **cannot** live under the agent's `0700` home: the human's `opencode` client must `chdir()` into the mount |
| Mount mechanism | idmapped bind mount: `mount -o bind,nosuid,nodev,X-mount.idmap=u:<me>:<agent-uid>:1 g:<me>:<agent-gid>:1` (`b:` when uid/gid pairs match) — `inner` = on disk, `outer` = as it appears in the mount (mount(8)). `<agent-uid>` = opencode-agent; `<agent-gid>` = the service's **effective** group (`Group=agent-workspace`), read from the sidecar |
| Server address | `http://127.0.0.1:4096` (localhost only) |

---

## Part 1 — Client: `skybox` (`/usr/bin/skybox`, POSIX sh)

- [x] Flow (implemented in `packaging/skybox`):
  1. Read sidecar; missing → "start it with `sudo systemctl start opencode-agent`".
  2. `src=$(realpath $PWD)`; `target=$projects_root/<basename>`.
  3. **Reuse check, no root needed**: `mountpoint -q` + device:inode equality
     (`stat -c '%d:%i'`) — a bind mount exposes the source inode unchanged, which
     replaces the old bindfs `--fsname` (bind mounts have no source label).
     Target taken by a *different* source (basename collision) → deterministic
     `-<sha256[:8]>` of the realpath.
  4. Mount: `sudo mkdir -p` + `sudo mount -o bind,nosuid,nodev,X-mount.idmap=...`.
     `nosuid,nodev` restore what FUSE gave for free; the idmap reproduces bindfs
     `--map=$USER/opencode-agent` in the kernel (files appear agent-owned; agent
     files are stored as the user).
  5. Health pre-check (`/api/info`, HTTP Basic as `opencode:<password>` —
     verified against serve 2.0.15) → exec `opencode --server $url <target>`
     with the password in the child's env only. **The agent-side path is
     passed, never the user's own path** (the server resolves files there).
- [x] `skybox --unmount` (sudo `umount`; resolves the hashed target on a
      basename collision — the old cwd-only path could miss it).
- [x] Mount lifetime documented: mounts persist until reboot or `--unmount`
      (not unmounted on client exit — other terminals reuse them).
- [x] `skybox --unmount` hardened: on "busy", print the processes pinning the
      mount (resolved `/proc/<pid>/{cwd,root,fd}` under the target — `fuser -m`
      is unusable because a bind mount shares its source's `st_dev`), then fall
      back to `umount -l` with the stale-idmap caveat.
- [ ] Edge-case sanity pass: leftover empty mountpoint dirs are reused (not
      treated as collisions); `--`/flag passthrough to opencode.

## Part 2 — Server side: systemd unit + sidecar

- [x] Unit `opencode-agent.service` (`packaging/opencode-agent.service`):
      `User=opencode-agent`, `Group=agent-workspace` (only for the sidecar's
      group read), `EnvironmentFile=/etc/opencode-agent/password`,
      `ExecStartPre=write-sidecar`, `serve --hostname 127.0.0.1 --port 4096`,
      hardening block verified on 2026-09-24 (`SystemCallFilter=@system-service`;
      `MemoryDenyWriteExecute` later dropped — see `AGENTS.md`),
      `RuntimeDirectory=opencode-agent` (`0750`; runtime state only — the
      sidecar), `ReadWritePaths=/var/lib/opencode-agent`
      (agent home + the disk-backed coding root, both under the package dir).
- [x] `write-sidecar` (`packaging/write-sidecar`): writes
      `/run/opencode-agent/server.json` (tmpfs, recreated per boot/start → always
      in sync after password rotation), `umask 027` → `0640` under `Group=`.
- [ ] Verify **mount propagation**: the unit runs in its own mount namespace
      (systemd hardening), expected to be a slave of the host so skybox mounts
      propagate in. Confirm on a fresh install that a host-side mount is visible
      to the server.
- [ ] Agent-user config (manual, not automated): deny-by-default `permissions`
      policy in `/var/lib/opencode-agent/home/.config/opencode/opencode.json`;
      provider credentials via `sudo -u opencode-agent -H opencode auth login`
      (direct exec works despite the `nologin` shell; `-H` sets `$HOME`).
- [x] Fix agent file creation on the idmapped mount: map the **effective**
      service gid (`Group=agent-workspace`, read from the sidecar). The old
      `id -g opencode-agent` mapped the passwd primary group, leaving the
      caller's `fsgid` uncovered so `fsuidgid_has_mapping()` failed every
      creation (`O_CREAT`/`mkdir`/`O_TMPFILE`) with `EOVERFLOW` while writes to
      existing files still worked (misread as a seccomp/permission bug). The
      README's `sudo -u opencode-agent touch` check used the primary group and
      so could not see it; use `-g agent-workspace`.
- [ ] Password rotation: `systemctl stop opencode-agent` → regenerate
      `/etc/opencode-agent/password` → `systemctl start` (sidecar rewritten by
      ExecStartPre; rotation signs out web sessions too).

## Part 3 — Arch package `opencode-skybox`

- [x] `PKGBUILD`, `pkgrel=3`: `depends=('opencode' 'curl' 'jq')` —
      **`bindfs` dropped** (it was AUR-only); sources updated
      (`skybox`, `write-sidecar`, `opencode-agent.service`); `sha256sums`
      refreshed.
- [x] `README.md` rewritten as the design doc.
- [x] `.install` hook comment updated.
- [x] Stripped the residual `(rev. N)` labels from the packaging tree
      (`PKGBUILD`, `packaging/skybox`, `packaging/write-sidecar`,
      `packaging/opencode-skybox.install`). Comment-only → packaging-only, so it
      went out with a `pkgrel` bump (8 → 9), not a silent checksum re-cut. See
      `AGENTS.md` ("Versioning & releases").
- [x] `scripts/release` (bash; `mise.toml` exposes it as `mise run release`):
      delegates the checksum refresh to `updpkgsums` (which regenerates the
      block from the files in `source=()` order — makepkg matches sums to
      sources *positionally*, `verify_integrity_sums`, so a hand-pasted block
      could drift out of order or length) and adds only the version bump it has
      no tool for (`pkgrel` +1, or `--pkgver V` resetting `pkgrel` to 1).
      `updpkgsums` writes the `PKGBUILD` only
      after makepkg succeeds, so a failure leaves it untouched. Commit/tag stay
      manual. Lives in `scripts/`, not next to the `PKGBUILD`, since it edits
      the packaging rather than shipping with it.
- [x] Disk-backed coding root (`pkgver 1.1.0`): package dir
      `/var/lib/opencode-agent` with `home/` (0700) + `coding/` (0750, tmpfiles
      `D` boot-flushed); `skybox`/`write-sidecar` point at the new path;
      `.install` migrates old-layout installs (home → `home/`) before start.
      Reboot + `pacman -U` upgrade tests still pending.
- [ ] Build `1.1.0-1` and re-test: fresh install, sidecar mode/group,
      skybox mount/idmap-direction/reuse/unmount, upgrade run (incl. the
      old-layout migration), remove run, reboot flush
      (coding/ empty, home/ intact).
- [ ] `.install` teardown per policy (see open decisions).
- [x] Earlier-design leftovers removed: `packaging/setup-agent-workspace.py`, top-level
      `setup_agent_workspace.py`, stale `opencode-skybox-1.0.0-{1,2}-any.pkg.tar.zst`.
      `packaging/.gitignore` now excludes makepkg artifacts (`*.pkg.tar.zst`,
      `src/`, `pkg/`) so builds don't re-enter the tree.

## Acceptance criteria

- [ ] Fresh box → `sudo pacman -U opencode-skybox-1.1.0-1-any.pkg.tar.zst` →
      unit active; `ls -l /run/opencode-agent/server.json` shows
      `opencode-agent agent-workspace` `0640`; `id -nG opencode-agent lukas`
      both list `agent-workspace`; `ls -ld /var/lib/opencode-agent{,/home,/coding}`
      shows `0750 opencode-agent:agent-workspace`, `0700 …`, `0750 …`.
- [ ] In `~/documents/coding/rust`: `skybox` → one sudo prompt → mounted at
      `/var/lib/opencode-agent/coding/rust`; **idmap direction verified**:
      agent-side file shows the agent's uid:gid, and a file created there is
      stored as `1000:1000` (the human); second `skybox` prints
      "already mounted"; sessions scoped to the agent-side path; a second
      terminal joins the same server.
- [ ] Basename collision: two projects named `rust` → second mounts at
      `coding/rust-<sha256[:8]>`; `skybox --unmount` in each directory removes
      the correct mount.
- [ ] `skybox --unmount` → mount gone; after reboot nothing is mounted (by
      design).
- [ ] `sudo pacman -R opencode-skybox` → no opencode-agent processes, no
      `/etc/opencode-agent`, no sidecar, user+group per policy.

## Open decisions (defaults recommended)

- [ ] `pkgrel=3` rebuild + fresh-install test (default).
- [x] Removed the old `setup-agent-workspace.py` (packaging + top level) and the
      stale tarballs; `packaging/.gitignore` added.
- [ ] Collision suffix: `sha256[:8]` (default) vs already-rare fixed suffix on
      every mount; `skybox --unmount <dir>` for other-than-cwd (default: cwd only).
- [ ] Agent home purge on uninstall: keep (default, credentials preserved) vs
      `userdel -r`.
- [ ] Unmount live exports in `pre_remove` (default: leave until reboot) vs best
      effort `umount` of every entry under the coding root.
