# Plan: disk-backed coding root

Status: **proposed** · branch `docs/disk-backed-coding-root` · 2026-10-11

Move the coding root (`projects_root`, where `skybox` mounts exports and where
agents create worktrees) off the `/run` tmpfs onto disk, inside the service's
own package directory, keeping the reboot lifetime it has today: the workspace
is flushed at every boot via a tmpfiles.d `D` entry. Nothing else about the
design changes.

## Problem

The coding root is the service's tmpfs `RuntimeDirectory`
(`/run/opencode-agent/coding`). `/run` is mounted by systemd with a
compiled-in size, not a per-service setting:

```c
/* systemd v262, src/basic/mountpoint-util.h */
#define TMPFS_LIMITS_RUN  ",size=20%,nr_inodes=800k"
```

On this box that is 6.1 GiB (20% of 30 GiB RAM), shared with everything else in
`/run`. There is no unit knob for it — the only `RuntimeDirectorySize=` systemd
still has is logind's, for `/run/user/$UID`. And every byte stored under the
coding root lives in RAM/swap: worktree checkouts and build directories (a
single Rust worktree held ~700 MB of `target/`, observed 2026-10-11).

Tmpfs is the wrong medium for that payload. The fix is disk, not a bigger
tmpfs: a size knob would still waste RAM and still cap out at a fraction of it.

## Decision

```
/var/lib/opencode-agent/            0750 opencode-agent:agent-workspace   ← package dir
├── home/                           $HOME — 0700 opencode-agent          ← private
└── coding/                         workspace — 0750 …, flushed at boot   ← shared
/run/opencode-agent/                RuntimeDirectory: server.json         ← unchanged
```

- `/var/lib/opencode-agent` is the **package directory** (UAPI.9
  `/var/lib/package/`: "Persistent private data of the package"); the private
  home and the shared workspace sit side by side under one name.
- `home/` stays `0700`, so the shared surface is exactly `coding/`. The group
  only needs traversal on the parent, and the stated model — "the group's only
  job is the sidecar and the coding root" — stays true.
- `coding/` is flushed at **every boot** via tmpfiles.d (explicitly requested;
  same semantics as the old tmpfs). Mounts die at reboot independently — they
  are host mounts, unrelated to the backing filesystem.
- The sidecar stays in the tmpfs `RuntimeDirectory`: it is runtime state,
  regenerated on every start.
- No unit environment changes: `SetLoginEnvironment=yes` and `$HOME` come from
  the passwd entry (verified on the running server: `HOME` matches passwd).

### Rejected alternatives

| Option | Why not |
|---|---|
| `/var/lib/opencode-agent-coding` | FHS-legal but off-convention: `/var/lib/<name>` is one identifier per package. Suffixed siblings (e.g. Debian `mysql-files`) exist for *different ownership*, not naming convenience. |
| `/var/lib/opencode-skybox` | A second top-level directory for the same service; unnecessary once the home moves under the package dir. |
| Widen the home to `0750` and put `coding/` inside it | The no-migration alternative. Works, but makes the home itself the shared root and widens the group's job; the split keeps `0700` private. |
| Keep `0700` home; bind `coding` to `/run/opencode-agent/coding` | Zero path churn, but adds a `.mount` unit + `RequiresMountsFor=` and a hidden second path name — machinery for a boundary that buys little here. |
| `/var/tmp`, `/tmp` | FHS reserves `/var/tmp` for data surviving reboots (we flush), and `PrivateTmp=true` gives the unit private `/tmp` and `/var/tmp` — host-side exports mounted there would be invisible to the server. |
| `/var/cache` | Cache semantics: regenerable and deletable at any time. Worktrees are neither. |
| Own tmpfs with configurable `size=` | Fixes the cap, not the RAM residency. |

## Changes

### `packaging/opencode-skybox.tmpfiles` → `/usr/lib/tmpfiles.d/opencode-skybox.conf` (new)

```
d /var/lib/opencode-agent         0750 opencode-agent agent-workspace
d /var/lib/opencode-agent/home    0700 opencode-agent opencode-agent
D /var/lib/opencode-agent/coding  0750 opencode-agent agent-workspace
```

`D` creates and empties the directory when `systemd-tmpfiles --remove` runs —
at boot only, via `systemd-tmpfiles-setup.service`. systemd's `rm_rf` stops at
mount points, so it can never delete through a live export.

### `packaging/write-sidecar`

- `projects_root=/var/lib/opencode-agent/coding`
- comment updates (disk-backed, flushed at boot, group traversal through the
  package dir).

### `packaging/opencode-agent.service`

- comments only: the `RuntimeDirectory=` comment no longer claims the coding
  root. `ReadWritePaths=/var/lib/opencode-agent` already covers `home/` and
  `coding/`; `RuntimeDirectoryPreserve=yes` is no longer load-bearing (it
  existed so live mounts under the runtime dir weren't orphaned) but is
  harmless — keep it, or drop it as a follow-up cleanup.

### `packaging/opencode-skybox.install`

- `useradd -r -m -d /var/lib/opencode-agent/home -s /usr/bin/nologin opencode-agent`
  (fresh installs).
- run `systemd-tmpfiles --create /usr/lib/tmpfiles.d/opencode-skybox.conf`
  before starting/enabling the service.
- `post_upgrade`: migrate the old layout when detected (below), **before** the
  service starts.
- `post_remove`: update messages/paths — the package dir now holds both the
  home (kept) and the workspace.

### `packaging/PKGBUILD`

- add the tmpfiles file to `source=()` and install it in `package()`.
- `pkgver` → `1.1.0` (behavior change) via `mise run release --pkgver 1.1.0`.

### Docs

- `README.md`: components table, the "why `/run`" rationale, security model
  (group's job), verifying steps, limitations, remove.
- `todo.md`: contract table (`Projects root`), open items.
- `AGENTS.md` (this repo): dated decision note recording the move — RAM/6 GiB
  cap → disk, home/workspace split, boot flush.
- Agent global config (manual, outside the package):
  `/var/lib/opencode-agent/.config/opencode/AGENTS.md` — worktrees become
  `/var/lib/opencode-agent/coding/worktrees/<name>`.

## Migration (existing installs)

A directory cannot be moved into itself, so the home moves via a temporary
name. All moves are same-subvolume renames (`/var/lib` is on `@root`) —
instant, not a multi-GB copy.

```sh
systemctl stop opencode-agent
mv /var/lib/opencode-agent /var/lib/.opencode-agent.migrate
mkdir /var/lib/opencode-agent
mv /var/lib/.opencode-agent.migrate /var/lib/opencode-agent/home
usermod -d /var/lib/opencode-agent/home opencode-agent   # no -m: already moved
rmdir /var/lib/opencode-agent/home/coding                # empty leftover from the old design
systemd-tmpfiles --create /usr/lib/tmpfiles.d/opencode-skybox.conf
systemctl start opencode-agent
```

Detection in `post_upgrade`: the user's passwd home is still the old path and
the directory exists. The hook must sequence stop → migrate → start (the
current `post_upgrade` calls `post_install`, which starts the service, so the
order needs reworking).

Commits made in agent worktrees live in the exported repo's object DB, so old
tmpfs checkouts were disposable anyway; `git worktree prune` clears the stale
admin entries they leave behind.

## Implementation order

1. tmpfiles fragment + PKGBUILD wiring.
2. `write-sidecar` path.
3. Unit comments.
4. `.install` (useradd home, tmpfiles, migration).
5. README/todo/AGENTS.md notes.
6. `mise run release --pkgver 1.1.0`; build; fresh-install + upgrade tests.
7. Update the agent's global config (after the package is upgraded).

## Verification

- [ ] `systemd-tmpfiles --create` idempotent; `ls -ld` shows `0750` package
      dir / `0700 home` / `0750 coding`.
- [ ] Server `$HOME`:
      `tr '\0' '\n' < /proc/$(pgrep -f 'opencode serve')/environ | grep ^HOME=`
      → `/var/lib/opencode-agent/home`.
- [ ] `skybox` in a project: mount appears at `coding/<name>`; `findmnt`/`df`
      report btrfs, not tmpfs.
- [ ] Probe file + a `git worktree add` under `coding/`, reboot: `coding/`
      empty, `home/` intact, sidecar recreated.
- [ ] `pacman -U` upgrades an old-layout install through the migration;
      `pacman -R` + reinstall is clean.

## Notes

- `coding/` lives on the root subvolume (`@root`); if disk growth ever matters,
  it can move to its own subvolume/quota later.
- `git worktree add` creates missing parent directories (verified), so
  `coding/worktrees/` needs no tmpfiles entry.
- Leftovers under `coding/` are agent-owned; the boot flush is the cleanup
  path — no sudo needed by the human.
- After the change lands, fold the durable parts into `README.md`/`AGENTS.md`
  and delete this file (or keep it on the branch as the design record).
