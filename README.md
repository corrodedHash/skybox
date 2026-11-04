# opencode-skybox

Run OpenCode as a dedicated OS user (`opencode-agent`) behind a systemd
service, and hand it **only the project you choose**, on demand, from any
shell.

`skybox` exports the current directory into the agent's private tree as a
**kernel idmapped bind mount**: your files appear owned by the agent *inside
the mount* (so the agent can edit them), while files the agent creates are
stored as **you** on disk. The agent never receives your account or any of
your other permissions.

---

## Why this exists

Running a coding agent as your own account is risky. An agent reads files, runs
shell commands, and writes files; if it runs as **you**, it can read your SSH
keys, your browser profile, your other projects — everything you can. OpenCode's
permission rules are a *guardrail*, not a boundary: `shell` commands run with
the full authority of the host user, and a confused or malicious agent can
bypass pattern-matched rules.

The robust fix is a **separate OS user**: what you export is what the agent has,
enforced by the kernel. But a separate user cannot edit your files, and files it
creates belong to it. `skybox` bridges exactly that gap — for one directory at a
time, and nothing more.

---

## How the export works

In a project directory:

```sh
skybox
```

which (after one `sudo` prompt) runs the equivalent of:

```sh
mount -o bind,nosuid,nodev,X-mount.idmap=u:<you>:<agent-uid>:1 g:<you>:<agent-gid>:1 \
      "$PWD" /var/lib/opencode-agent/coding/<basename>
```

The idmap is the whole trick. `mount(8)` defines it as:

> the **inner** ID is the starting ID **as stored in the filesystem**, and the
> **outer** ID is the starting ID **as it appears in the new mount**.

So with you at `1000:1000`, the agent's uid `1001`, and the service's effective
group (`Group=agent-workspace`) `1002`:

| | On disk (as you) | Inside the mount (as the agent) |
|---|---|---|
| Your existing files | `1000:1000` | appear `1001:1002` → agent can edit |
| Files the agent creates | stored `1000:1000` | created as `1001:1002` → still yours |

The **gid side must map the group the server process actually runs as** — the
unit's `Group=agent-workspace`, which exists only so the sidecar is readable by
you — not `opencode-agent`'s passwd primary group. Cover the wrong gid and the
caller's `fsgid` is unmapped, so the kernel's `fsuidgid_has_mapping()` rejects
every creation (`O_CREAT`/`mkdir`/`O_TMPFILE`) with `EOVERFLOW`, while writes to
existing files keep working. `skybox` therefore takes the gid from the sidecar,
which `write-sidecar` creates as that same runtime identity.

A single `b:<you>:<agent>:1` entry is used when the uid and gid pairs happen to
match; otherwise separate `u:`/`g:` entries (multiple mappings in one
`X-mount.idmap` are **space**-separated). This reproduces the one bindfs feature
the old design used (`--map=$USER/opencode-agent`) in the kernel.

### Why an idmapped mount, not bindfs

An earlier design used a root-run `bindfs` FUSE mount; the current one uses
`X-mount.idmap`:

- **No FUSE daemon** — no `/etc/fuse.conf`, no `allow_other`, no bindfs process,
  and no FUSE round-trips on the agent's read/write/git traffic.
- **No AUR dependency** — `bindfs` is not in the official repos; `mount` is
  already present on every Arch system (util-linux ≥ 2.39 for `X-mount.idmap`).
- **Kernel-accurate semantics** — file creation is reverse-mapped by the VFS, so
  there is no daemon to keep in sync.
- **`nosuid,nodev` restore what FUSE gave us for free** — bindfs silently ignores
  setuid/setgid bits and denies device nodes; a native bind mount does not, so we
  ask for it explicitly.

---

## Components

| Piece | Where | What it does |
|---|---|---|
| Service | `opencode-agent.service` | Runs `opencode serve` on `127.0.0.1:4096` as `User=opencode-agent`, hardened (`ProtectSystem=strict`, `NoNewPrivileges`, empty `CapabilityBoundingSet`, `SystemCallFilter`, …). W^X (`MemoryDenyWriteExecute`) is intentionally **off** — see D2. |
| Sidecar | `/run/opencode-agent/server.json` | `{"url","password","projects_root"}`, rewritten by `write-sidecar` on every start (tmpfs runtime state). Owner `opencode-agent:agent-workspace`, mode `0640`. |
| Password | `/etc/opencode-agent/password` | `OPENCODE_SERVER_PASSWORD=…` read by systemd as root (`root:root 0600`); the agent never needs to read it. |
| Client | `/usr/bin/skybox` | Reads the sidecar, exports the cwd with an idmapped mount, health-checks the server, and execs `opencode --server … <agent-side-path>`. |
| Coding root | `/var/lib/opencode-agent/coding` | Mount targets live here. Disk-backed (a package directory under `/var/lib`, not tmpfs), `opencode-agent:agent-workspace 0750`, flushed at every boot by a `tmpfiles.d` `D` entry — so it has the same reboot lifetime the tmpfs `RuntimeDirectory` had. |

The shared group `agent-workspace` has two jobs: letting **you** read the
sidecar's password and traverse the (0750) package directory to reach the coding
root. There is no shared *home* directory, no setgid, no default ACLs, and no
`/srv`.

The coding root deliberately does **not** live under the agent's `0700` home:
the human client's `opencode` process must `chdir()` into the mount, and the
package dir is the only shared surface. Earlier it was the service's tmpfs
`RuntimeDirectory` (`/run/opencode-agent/coding`); that spent RAM/swap on
worktree checkouts and build dirs and was capped by systemd's compiled-in `/run`
size (`size=20%`), so it moved to disk. The private home stays `0700` and the
boot flush is preserved via `D` (the sidecar stays in the tmpfs runtime dir: it
is regenerated on every start).

The agent-side path is what `skybox` passes to `opencode` — the server resolves
files relative to that path, so your own `~` path is never handed to the agent.

---

## How `skybox` decides where to mount

For `src = realpath($PWD)` and `target = $projects_root/$(basename $src)`:

1. **Already mounted from this source?** Reuse it. Detection is `mountpoint -q`
   plus a device:inode comparison (`stat -c '%d:%i'`): a bind mount presents the
   source inode unchanged, which identifies the source without a `--fsname`
   equivalent (bind mounts have none).
2. **Target taken by a *different* source** (basename collision)? Fall back to a
   deterministic `$projects_root/<basename>-<sha256[:8]>` of the realpath.
3. Otherwise mount at the clean `<basename>` (a leftover empty mountpoint from a
   previous unmount is reused, not treated as a collision).

`skybox --unmount` reverses this for the current directory — including the
hashed target on a collision.

Mounts live until **reboot or `--unmount`**, not until the client exits: other
terminals share the same server and may still be using the mount.

A bind mount is pinned by any process with a cwd, root, or open file *inside* it
— usually the `opencode` client, which `chdir()`s into the agent-side path.
`skybox --unmount` names those processes (matching resolved
`/proc/<pid>/{cwd,root,fd}` paths — **`fuser -m` cannot**, because a bind mount
shares its source's `st_dev`, so `fuser` matches by device and lists the whole
filesystem), then falls back to a lazy `umount -l`. A lazy unmount only
*detaches* the mount: anything still holding it keeps the old, detached
instance — **including its idmap** — so quit or restart those processes before
re-running `skybox`, or the session keeps using the stale mount (an old idmap
keeps failing creation with `EOVERFLOW`).

---

## Requirements

- Linux with idmapped-mount support (kernel ≥ 5.12; btrfs ≥ 5.15, ext4/xfs/fat
  and others). The **source** filesystem must support it.
- util-linux ≥ 2.39 (`mount -o X-mount.idmap=…`), `coreutils` (`stat`), `jq`,
  `curl` — all in `base`/official repos.
- `sudo` for the one-time mount per project.

---

## Install

```sh
sudo pacman -U opencode-skybox-1.1.0-2-any.pkg.tar.zst
sudo usermod -aG agent-workspace "$USER"   # then re-login (or: newgrp agent-workspace)
skybox                                     # from any project directory
```

The package creates the `agent-workspace` group and the `opencode-agent` system
account (a package owns its service account — cf. `postgres`, `mysql`), generates
`/etc/opencode-agent/password`, and enables/starts the service. The agent user
must be configured once with a deny-by-default `permissions` policy and provider
credentials (see `commitments.md`).

Everything in `packaging/` installs under `/usr`; sources are plain files next
to the `PKGBUILD` and will move to their own git repo later. Maintenance
scripts live outside it, in `scripts/`, and are wired up as
[mise](https://mise.jdx.dev/) tasks (`mise tasks`).

---

## Releasing

A **behavior change** bumps `pkgver`; a **packaging-only** change bumps
`pkgrel`. `mise run release` does the version bump and refreshes `sha256sums`
in one step:

```sh
mise run release                   # refresh the sums, pkgrel + 1
mise run release --pkgver 1.1.0    # a real version change (resets pkgrel to 1)
```

The rule lives in `AGENTS.md` ("Versioning & releases"); why the `PKGBUILD` is
the version and not a `rev. N`: D4.

The task body is `scripts/release`, a small bash script that leans on
`updpkgsums`: that regenerates the checksum block from the files in `source=()`
order, which is what makepkg itself expects (sums are matched to sources
**positionally**, so a hand-pasted block that is reordered or partly updated
verifies the wrong file against the wrong hash). The script only adds the part
`updpkgsums` has no tool for — the version bump: `pkgrel` goes up by one, and
`pkgver` only when you pass `--pkgver`. `updpkgsums` writes the `PKGBUILD` only
after makepkg succeeds, so a failure leaves it untouched. Inspect the result with
`git diff packaging/PKGBUILD`; committing and tagging stay manual — the commit
message is the release note.

---

## Verifying

```sh
systemctl status opencode-agent
ls -l /run/opencode-agent/server.json      # opencode-agent agent-workspace 0640
id -nG opencode-agent "$USER"              # both list agent-workspace
ls -ld /var/lib/opencode-agent          # 0750 opencode-agent agent-workspace
ls -ld /var/lib/opencode-agent/home     # 0700 opencode-agent opencode-agent
ls -ld /var/lib/opencode-agent/coding   # 0750 opencode-agent agent-workspace
# $HOME comes from the passwd entry:
tr '\0' '\n' < "/proc/$(pgrep -f 'opencode serve')/environ" | grep '^HOME='
#   -> HOME=/var/lib/opencode-agent/home
```

In a project, after `skybox`:

```sh
findmnt -T /var/lib/opencode-agent/coding/<basename> -o TARGET,SOURCE,FSTYPE,OPTIONS
mountpoint /var/lib/opencode-agent/coding/<basename>

# idmap direction: agent-side file shows the agent's uid:gid …
stat -c '%u:%g %n' <your-project>/some-file \
                   /var/lib/opencode-agent/coding/<basename>/some-file
# … and a file created there is stored as YOU. Reproduce the *service*
# identity (Group=agent-workspace), not the passwd primary group —
# plain `sudo -u opencode-agent` uses the primary group and hides a broken
# gid mapping (creation would keep failing with EOVERFLOW for the service):
sudo -u opencode-agent -g agent-workspace touch /var/lib/opencode-agent/coding/<basename>/probe
stat -c '%u:%g %n' <your-project>/probe
```

After a reboot, `/var/lib/opencode-agent/coding` is empty again (the tmpfiles
`D` entry) while `home/` is intact.

If the agent-side path does not appear in the server at all, that is a mount
*propagation* issue (the unit runs in its own mount namespace), not a mapping
issue — see limitations.

---

## Disposable test VM (MVP)

For work that wants a machine of its own — Docker/podman, system packages, an
opaque build script — the host can boot a disposable Debian guest:

```nu
sudo pacman -S --needed rust libvirt qemu-base qemu-img cloud-image-utils passt
cargo build --release --manifest-path vm/Cargo.toml
mise run vm:up          # or ./vm/target/release/vm up
```

`vm up` and `vm down` are one Cargo binary (`vm/`) with two subcommands; each
prints `[n/N]` stage headers, so a slow or failed step is named. `vm up` creates
a per-run ed25519 key, bakes the public half into a cloud-init seed, and defines
a libvirt domain (`qemu:///system`, KVM, 4G, ssh forwarded to `127.0.0.1:4097`)
booting a pinned Debian 13 cloud image. QEMU runs as libvirt's own
`libvirt-qemu` account, so there is no extra user to create and no `kvm` group
change. It then installs the private half plus a `Host vm` block into the
agent's `~/.ssh/config`. The agent then runs `ssh vm`, copies work in with
`rsync -az -e ssh ./ vm:/srv/ws/`, and tests there. `mise run vm:down` powers
the guest off, undefines the domain, and removes the run dir and key.

This does not change the skybox boundary: the guest has no host filesystem, no
host credentials, and a per-run key that dies with it. It is a test box, not a
network jail — guest egress is open for `apt`/Docker. The agent cannot boot it
itself (its sandbox has no `/dev/kvm` and no sudo), so `vm up`/`vm down` are
human steps. Build layout and failure notes: `vm/README.md`.

---

## Rotating the password

The password is generated once by the `.install` hook, lives in
`/etc/opencode-agent/password` (root:root `0600`, read by systemd as root), and
is never read by the agent. Rotation is manual:

```sh
sudo systemctl stop opencode-agent
sudo sh -c 'umask 077; printf "OPENCODE_SERVER_PASSWORD=%s\n" "$(head -c 32 /dev/urandom | base64)" > /etc/opencode-agent/password'
sudo systemctl start opencode-agent
```

`write-sidecar` rewrites `/run/opencode-agent/server.json` on every start, so a
new `skybox` picks the password up immediately. Already-running clients keep the
old one in their environment and fail to authenticate until restarted; web
sessions are signed out.

---

## Security model

- **Containment:** the agent runs as `opencode-agent`; it gets none of your
  identity, groups, or capabilities, and cannot read anything you did not
  export. The idmap only relabels IDs on that one mount; it does not put the
  agent into your account.
- **Within the exported subtree** the agent is the *apparent owner*, so it can
  read, write, `chmod`, and delete there — including touching the real files
  through the mount. That is the same power bindfs `--map` gave it, and it is the
  point: "do changes as the user, for this worktree."
- **`nosuid,nodev`** keep setuid/setgid and device nodes inert on the mount; the
  service additionally sets `RestrictSUIDSGID=true`.
- **W^X is intentionally off** (`MemoryDenyWriteExecute=false`). It is not the
  boundary (the OS user + mount is), the agent already runs code from the
  export, and it hard-breaks Node/WASM (V8 aborts; `--jitless` removes
  WebAssembly), `hk`, and `gdb`. Rationale and evidence: D2 in
  `docs/decisions.md`.
- **Non-recursive bind:** nested mounts under the exported directory are not
  exposed (same as bindfs), which is good for containment.
- **Guardrail on top:** the OS user is the boundary; a deny-by-default
  `permissions` policy in the agent user's OpenCode config is the guardrail.

---

## Known limitations

- **Root at mount time.** The mount is created with one `sudo` per project (as
  with bindfs).
- **Unmapped IDs collapse to `65534` (nobody/nogroup).** Anything in the worktree
  not owned by you (and your mapped gid) becomes overflow and is not writable.
  A git worktree is normally uniformly yours; verify if yours is not.
- **Source filesystem support required.** If a project lives on NFS or another
  filesystem without idmapped-mount support, the mount fails. Your `~` is
  btrfs, which supports it.
- **Mounted subtree is owner-power**, as described above — idmapped mounts do not
  give a *narrower* privilege than bindfs did.
- **Coding root consumes disk.** Worktrees and build artifacts under
  `/var/lib/opencode-agent/coding` live on disk (the root subvolume) instead of
  RAM/swap, but they are not quota-limited and are only cleared at reboot.
- **Mount namespaces.** The service runs under systemd hardening
  (`ProtectSystem=strict`), i.e. its own mount namespace. Host mounts are
  expected to propagate in (the namespace is a slave of the host); confirm this
  on a fresh install.
- **Mounts persist** until reboot or `skybox --unmount`. If pinned (see the
  export section) the unmount falls back to `umount -l`, which detaches the
  mount but does not release the processes still holding the old instance.

---

## Remove

```sh
sudo pacman -R opencode-skybox
```

Stops and disables the service, removes `/etc/opencode-agent` and the sidecar,
and removes the service account. The package dir `/var/lib/opencode-agent` is
kept (the agent home — config + credentials — and the coding root); clean it
deliberately with `sudo rm -rf /var/lib/opencode-agent`. Any live exports are
unmounted on reboot. Policy and rationale: D6.

---

## Where the design lives

| File | Contents |
|---|---|
| `docs/decisions.md` | append-only `Dn` records: the choice, why, and what would change it |
| `commitments.md` | work in flight, each with an exit condition |
| `docs/ideas/` | open questions, deleted once decided |
| `AGENTS.md` | conventions and invariants for anyone (or anything) changing this repo |
