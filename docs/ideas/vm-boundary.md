# A KVM guest instead of a host export?

**Status:** idea, undecided. Nothing here is implemented; no file outside this
note changed because of it.
**Captured:** 2026-10-25, against `pkgver 1.1.0` (`pkgrel 2`).
**Related:** `README.md` ("Security model", "Known limitations"), `AGENTS.md`
("Principle: the boundary is the OS user", "coding root is disk-backed"),
[containers-vs-os-user.md](containers-vs-os-user.md), `todo.md`.

---

## The question

Four questions arrived bundled; keeping them apart is most of the work:

1. **Is a VM a stronger boundary?** Yes, strictly: it is the only option on the
   table where a bad command line fails *closed* and where the agent may become
   root without touching anything the human owns.
2. **Does it replace `skybox`?** Probably not. Leading answer: **coexist**, with
   a selection rule (§3). A VM costs a boot, ~0.6–0.9 GB of RAM, and the live
   worktree; that is a bad trade for "edit my repo with my toolchain".
3. **What is it for, then?** Work where the *tooling* is the problem, not the
   diff: running Docker/podman, opaque build scripts, a repo you do not trust
   yet, anything that wants to install system packages.
4. **What does it cost to own?** More code than `skybox`, in a new place
   (image, cloud-init, hypervisor lifecycle, relay, shim, nftables). It deletes
   the most arcane code in this repo and replaces it with a different, larger,
   more standard surface (§2).

The one-sentence version: **`skybox` stays the default for editing code you
own; a disposable guest is the answer for running code you do not.** Both are
opt-in, both review through git, and neither trusts the agent.

---

## 1. What the VM buys

1. **A boundary that survives a bad command line.** Today the boundary is the
   uid plus a *mount you asked for*: `skybox` cannot be talked into exporting
   `~/.ssh` because it only ever mounts `$PWD`, but an agent that can run
   `sudo`/`podman`/`nsenter` reminds you that the uid is one layer, not a box.
   A guest has no host filesystem to be tricked into opening.
2. **Root inside is fine.** `pacman -S`, `make install`, a broken `PATH`, a
   kernel module — all of it is disposable. No `NoNewPrivileges`/seccomp/`MDWE`
   reasoning per tool; the `AGENTS.md` W^X, `hk`, V8 and `ptrace` notes simply
   stop applying inside.
3. **Docker/podman works without weakening anything.** `opencode-agent.service`
   sets `RestrictNamespaces=true`, so rootless podman in the current unit is
   blocked ([containers-vs-os-user.md](containers-vs-os-user.md) §4.9). In a
   guest, podman is just a package.
4. **The export machinery disappears.** No idmap direction, no `EOVERFLOW`
   diagnosis, no basename collisions, no `/proc/*/{cwd,root,fd}` busy-holder
   scan, no lazy-umount stale-idmap trap (`README.md`). `/srv/ws` is a fresh
   clone on a private disk.
5. **The coding root disappears.** No `/var/lib/opencode-agent/coding`, no
   tmpfiles `D`, no "disk-backed vs tmpfs `/run`" decision. The workspace dies
   with the overlay.
6. **A real "throw it away" story.** `rm -rf /` in the guest is a test, not an
   incident; the next run boots clean.
7. **No long-lived secret of value in the box.** Best case (§5): no provider key
   (shim), no GitHub credential (relay), and a per-run git key that dies with
   the guest.

---

## 2. What it costs

1. **Boot latency and RAM, per run.** Cold boot of a pinned cloud image is
   ~15–40 s (an estimate; experiment E1), and idle RAM is ~0.6–0.9 GB —
   `opencode serve` alone is **429 MiB** here, plus a 120–250 MB guest OS. The
   earlier draft's "idle guest 250–400 MB" was the OS only. With Docker layers
   pulled, the guest legitimately grows to its full allocation; no balloon
   reclaims that.
2. **No live worktree.** This is the real workflow change: the agent's edits
   exist in the guest, you see them as a pushed branch. `skybox` wins whenever
   the feedback loop matters (watch the diff, test in another terminal, edit
   the same file).
3. **The relay becomes authoritative.** "Disposable" and "the only copy of the
   work" are incompatible: the relay repo is now something to back up, and a
   failed push loses the run.
4. **A new component tree to own:** pinned base image, cloud-init renderer,
   `virtiofsd`, nftables rules, LLM shim, second sshd, `agent-vm`/GC. It is
   more code than `skybox`, and none of it can live in an `arch=('any')`
   package that builds offline (`PKGBUILD` has the same constraint the
   container idea ran into: no image build at install time).
5. **Privilege is not eliminated, only moved.** QEMU must run as a *distinct*
   uid for the nftables rules to mean anything, so each run starts a system
   unit (sudo/polkit once per run). `skybox` needs one `sudo` for the mount;
   the VM needs one for the lifecycle. Neither is sudo-free today.
6. **Two modes drift.** Two ways to configure the agent means two copies of
   `AGENTS.md`/`opencode.json` rendering, two credential paths, two answers to
   "where does the agent work". Keep the shared parts shared (§3.2).
7. **Debugging is farther away.** A failed boot is a serial log; a hung run is
   QMP. That is fixable (ship the log, keep it on failure), but it is not the
   `git status` loop you have now.
8. **KVM dependency.** No `/dev/kvm` (nested VPS, some CI) means no VM. The
   fallback is containers (option C there) or gVisor, i.e. a weaker boundary,
   not a smaller VM.

---

## 3. Relationship to `skybox`, and the selection rule

### 3.1 Why not "replace"

Replacing `skybox` outright would delete the fast path to serve a slow path.
The two have different optima:

| | `skybox` (uid + idmapped mount) | KVM guest |
|---|---|---|
| Start cost | 0 (server already running) | boot + cloud-init |
| Idle RAM (agent only) | one shared server | 0.6–0.9 GB per run |
| Live worktree / instant diffs | yes | no (git push + review) |
| Docker / system packages | blocked (`RestrictNamespaces`) | free |
| Opaque build scripts, untrusted repo | runs as `opencode-agent` on your files | disposable |
| Boundary quality | uid + mount, fails closed only for mounts it makes | hardware |
| Failure mode of a bad command | delete the export (you have backups) | delete the guest |

**Selection rule (default):**

- Agent edits *your* repo with *your* toolchain → `skybox`.
- Agent needs Docker/podman, installs packages, runs someone else's build, or
  you want the blast radius to be *nothing* → guest.

**Kill criteria for "replace":** if E1 shows cold boot ≤ ~15 s and idle
≤ ~500 MB, and a week of real work through the relay feels no worse than the
live worktree, then two modes are not worth their drift and the VM can become
the only mode. Until then, coexist is the leading option and this note stays an
idea.

### 3.2 What both modes must share

- the rendered `AGENTS.md` and permission policy (one source, two renderers);
- the review gate: `agent/*` → human merge, never a direct push to `main`;
- the provider credential story: today the agent user's auth file; in the guest
  a shim (§5.5) — same key, one owner;
- the client/server contract, `--server` + agent-side path, so muscle memory and
  the health check survive.

---

## 4. Host facts verified 2026-10-25

Useful before designing anything; several contradict the earlier draft.

| Fact | Value |
|---|---|
| RAM / threads / swap | 15.2 GiB / 16 / 4 GiB disk swap; `zram-generator` installed and `zram0` configured in `/etc/systemd/zram-generator.conf`, but **not active** (`zramctl` empty) |
| `qemu-desktop` | 11.1.2 — installed |
| `virtiofsd` | 1.14.0 — installed, binary is `/usr/lib/virtiofsd` (**not** on `PATH`) |
| `cloud-image-utils` | in `extra`, **not installed** (`cloud-localds` missing) |
| `podman` | 6.1.4 — installed (host side; the guest needs its own) |
| `opencode` | 2.0.32, `serve` RSS 429 MiB |
| systemd | 262 |
| Port 4096 | already used by `opencode-agent.service` — a guest forward must not use it |
| `/dev/kvm` from the agent's own sandbox | **absent** (`CapEff=0`): the harness can be written by the agent, but only the human can boot it |

The VM milestones are therefore human-run. That is a scheduling fact, not a
design one, but it decides who tests what.

---

## 5. Architecture (corrected)

```
you (host)                                    review gate: merge agent/* -> main
  │                                                  │  push (your key)
  │ opencode --server 127.0.0.1:4097                ▼
  ▼     (hostfwd -> guest :4096)                  GitHub
┌──────────────────────────────────────┐
│ QEMU guest (KVM), User=qemu-agent    │
│  - root inside is fine               │
│  - opencode serve :127.0.0.1:4096    │
│  - podman rootless (baked images)    │
│  - /srv/ws = fresh clone             │
│  - virtiofs: package caches only     │
└───────────┬──────────────────────────┘
            │ slirp; guest reaches only 10.0.2.2
            ▼
nft output, skuid qemu-agent: allow 127.0.0.1:{8080,2200}; reject everything else
   ├── :8080  LLM shim (uid llm-proxy)  -> pinned provider API
   └── :2200  relay sshd (uid relay)    -> /srv/relay/repo.git
```

Deltas from the draft, each for a reason:

1. **QEMU runs from a system template unit, not `systemd-run --user`.**
   `--user` runs QEMU as *you*, which silently defeats every `meta skuid`
   rule. A `opencode-vm@.service` with `User=qemu-agent` (and
   `MemoryHigh`/`MemoryMax`/`TasksMax`) is the only runnable form of §4.7.
2. **Host port 4097**, because 4096 is the existing service.
3. **No `post-receive` GitHub mirror by default.** Mirroring `agent/*`
   immediately (a) contradicts "review before mirroring", and (b) gives a
   compromised guest a *write* path to GitHub, where an `on: push` workflow on
   `agent/*` runs with repo secrets. The relay is the destination; you push
   after review. A scan-then-mirror hook is a later, optional feature.
4. **Per-run git key**, not a static `relay_authorized_keys`: generate, install
   for the run, revoke at teardown. A static key survives the guest, which is
   the one property this design is for.
5. **The cache share is load-bearing, not a convenience.** With egress closed,
   packages can only come from the image or from the cache. M4 cannot be
   deferred past M5 — it is what makes M5 survivable.
6. **Container images must be baked into the base image** (podman storage on
   virtiofs is genuinely broken: no inotify, overlay-on-FUSE). A pull-through
   registry mirror on the host (an allowlisted port, like the shim) is the
   escape hatch when "bake it" stops scaling.

Alternative substrates — krunvm, Brig, Firecracker, Docker Sandboxes and Cloud
Hypervisor — are compared in §13. The short answer is that a guest which runs
Docker, podman and possibly k3s needs a normal distro userland; only a full
cloud-image VM supplies that without rebuilding it.

### 5.1 Base image

Pinned Debian cloud image (`genericcloud`, sha256) for cloud-init maturity, or
`arch-boxes` if the guest should match the host. Bake in: `git`,
`openssh-client`, `podman` + `fuse-overlayfs` + `passt`/`slirp4netns`,
toolchains, **`opencode`**, and the container images you expect to need. Never
bake: keys, project code, `AGENTS.md` (rendered per run).

Baking `opencode` pins the guest version independently of the host package —
another argument for running the *client in the guest* in v1 (§5.8).

### 5.2 Disk

`qemu-img create -f qcow2 -b base.qcow2 -F qcow2 run.qcow2 40G` per run. The
overlay is the only writable disk; base is read-only and shared.

### 5.3 Workspace and relay

`/srv/ws` is cloned at boot from the relay (`ssh://agent@10.0.2.2:2200/…`).
Forced command, `no-port-forwarding,no-agent-forwarding,no-pty`, and a
`pre-receive` that accepts only `refs/heads/agent/*` (tags, notes, and `main`
rejected). Add `receive.maxInputSize` so a run cannot fill the relay disk.
The relay is a full clone of the project, created by the host script (this step
is missing from the draft's `agent-run`), and must be backed up.

### 5.4 Cache share

`virtiofsd --shared-dir …/cache --socket-path …` (defaults are already
`sandbox=namespace`, `announce-submounts`; do not pass them as if they were
hardening). Run it as its own uid with the cache dir owned by that uid, in the
same cgroup as QEMU, and mount it **read-mostly**: package caches only, never
podman storage, never `$HOME`.

Rules that stay from the draft: no 9p; the cache is untrusted input to the
host; nothing on the host executes out of it; size cap; prune. Add one the
draft missed: the cache is shared **across runs**, so run N can influence run
N+1's builds — acceptable inside the guest, which is the point of the hash
checking that package managers do, but it is an intra-guest persistence
channel, not just a convenience.

### 5.5 Egress

Slirp is open by default; close it at the host, keyed on the QEMU uid:

```
table inet agent { chain out {
  type filter hook output priority 0; policy accept;
  meta skuid qemu-agent ip  daddr 127.0.0.1 tcp dport { 8080, 2200 } accept
  meta skuid qemu-agent reject           # reject, not drop: fail fast and loud
  meta skuid llm-proxy  tcp dport 443 accept
} }
```

`reject` matters: with `drop`, a name lookup in the guest hangs for seconds and
the negative tests become flaky. Point the guest's `resolv.conf` at nothing so
DNS fails immediately rather than through slirp's 10.0.2.3.

`-netdev user,restrict=on` is the in-QEMU default-deny and is strictly better
where it fits, but per QEMU's docs it also cuts the guest→`10.0.2.2` path, so
the shim would have to be expressed as `guestfwd`. Keep the nft rule for v1;
evaluate `restrict=on` + `guestfwd` once the basics boot.

### 5.6 LLM shim

`127.0.0.1:8080`, its own uid, **pinned upstream**, honours only relative
paths, ignores client `Host` and absolute-URI request lines, refuses `CONNECT`.
Anything less is an open proxy for the guest. The guest gets a dummy key.
Consequences to accept:

- **key-based providers only** — OAuth/subscription flows (ChatGPT, Copilot,
  Anthropic OAuth) do not survive an `Authorization`-injecting proxy;
- the shim is a one-way exfil channel to the provider (it is a model call); the
  threat model accepts that explicitly;
- `opencode` fetches a **`models.dev` catalog** and caches it (the binary
  carries `Failed to fetch models.dev`); with egress closed a cold cache
  degrades model metadata. Pre-seed the catalog in the base image (E3);
- DNS for the upstream: pin the resolved address set at config time, or accept
  that the shim (trusted code) has ordinary egress. Do not pretend a single
  literal `<api-ip>` is stable behind a CDN.

### 5.7 Memory

Measured: 429 MiB for `opencode serve`, 120–250 MB for the guest OS. Budget
~0.7–1.0 GB idle, 8 GB cap, one run at a time.

- `-m 8G` + `memory-backend-memfd,share=on` (shared memory is required for
  vhost-user-fs), `merge=on` only if KSM is wanted;
- `free-page-reporting=on` is a hint; `deflate-on-oom` is not something to
  budget on — `MemoryMax` is the real ceiling;
- **`MemoryHigh` ≈ `MemoryMax`.** Guest pages are not reclaimable, so
  `MemoryHigh=8G` with an 8 GB guest and `MemorySwapMax=0` just throttles the
  VM forever;
- put `virtiofsd` in the same scope, or its page cache is uncounted.

### 5.8 Client location

`skybox` works because the host client can `chdir()` into the exported path
(`README.md`). In a VM, `/srv/ws` does not exist on the host, so "host TUI +
`--server`" is not free. For v1: **`ssh -t` into the guest and run the TUI
there** — no host path, no client/server version skew, and the terminal sees
only prompts. Revisit the host TUI (with a placeholder directory) only if
terminal-in-guest feels wrong (E5).

### 5.9 Lifecycle

`agent-vm` (host, small): create overlay → render seed ISO → start
`opencode-vm@<id>` (sudo once) → wait for ssh → attach → on exit poweroff via
QMP → destroy the run, keeping `serial.log` on failure. `agent-vm gc`: reap old
runs, cap the cache, check for orphaned overlays.

---

## 6. Milestones

| M | Deliverable | Acceptance |
|---|---|---|
| **M0** | Host prep: `cloud-image-utils`, `qemu-desktop`, `virtiofsd`; `qemu-agent`, `llm-proxy`, `relay` system users; nft table; zram decision | commands resolve, `nft list ruleset` loads, users exist |
| **M1** | Base image pinned (sha256), boots to serial, ssh via hostfwd **4097** | `uname -a` in guest; cold boot timed (E1) |
| **M2** | Overlay + cloud-init: user, per-run key, rendered `AGENTS.md`/`opencode.json`, opencode answering in-guest | TUI over `ssh -t`; config matches the repo |
| **M3** | Relay + forced command + `pre-receive`; clone and push | `agent/x` accepted, `main` rejected, key revoked after teardown |
| **M4** | virtiofs cache wired to the toolchains | second `go mod download` fast; podman storage still on guest disk |
| **M5** | Egress closed + shim | guest reaches only 8080/2200; real key absent; model catalog present |
| **M6** | Memory policy + system unit | idle RSS measured; `MemoryMax` breach kills the VM, host survives |
| **M7** | `agent-vm` / `agent-vm gc` | create→work→push→destroy in one command |
| **M8** | Negative suite (§7) | all pass |

Ordering constraint: M4 before M5 (see §5, delta 5).

---

## 7. Verification — the negative tests are the deliverable

- [ ] `curl -m5 https://example.com` in guest → fails **fast** (no 5 s timeout)
- [ ] `curl -m5 https://api.<provider>.com` → fails; only the shim works
- [ ] `curl -m5 http://10.0.2.2:4096` → fails (the *host's* agent server is unreachable)
- [ ] `curl -m5 http://10.0.2.2:<any other port>` and the host's LAN IP → fail
- [ ] `env | grep -iE 'key|token|secret'` → dummy only
- [ ] guest cannot see host `$HOME`, `~/.ssh`, `~/.config/gh` → no such mounts
- [ ] `mount | grep -E '9p|virtiofs'` → only the cache tag
- [ ] cache dir has no setuid binaries and no symlinks into `$HOME`
- [ ] shim refuses `CONNECT` and an absolute-URI/foreign-`Host` request
- [ ] push `agent/x` accepted; `main`, tags, and notes rejected
- [ ] force-push `agent/x` allowed; `main` rejected
- [ ] old (pre-teardown) key cannot push after the run is destroyed
- [ ] oversized push rejected (`receive.maxInputSize`)
- [ ] `podman run` works for a **baked** image; `podman pull` from the internet fails
- [ ] cold-cache opencode still lists models (catalog pre-seeded)
- [ ] guest `rm -rf /` → guest dies, host fine, next run boots clean
- [ ] two sequential runs sharing the cache → no corruption
- [ ] `kill -9` the QEMU pid → host unaffected, run reapable
- [ ] `MemoryMax` breach kills the guest, never the host

---

## 8. Open decisions (defaults recommended)

| Decision | Options | Default |
|---|---|---|
| Relationship to `skybox` | replace / **coexist** / separate tool | coexist (§3), revisit on E1 + a week of use |
| Guest distro | Debian cloud / arch-boxes / mkosi | Debian cloud (cloud-init) |
| Client | `ssh -t` in guest / host TUI + placeholder dir | `ssh -t` for v1 (E5) |
| Relay → GitHub | none / scan-then-mirror / auto-mirror | none (§5, delta 3) |
| Cache share | virtiofs / none / whole `~/.cache` | virtiofs, package caches only |
| Registry access | bake images / pull-through mirror / open | bake for v1, mirror when it hurts |
| Concurrency | serialized / containers-in-one-VM | serialized at 15 GiB |
| Session history | ephemeral / persisted agent home | ephemeral — say it out loud |
| Teardown | destroy / keep overlay on failure | destroy; keep `serial.log` only |
| Fallback without KVM | containers C / gVisor / none | containers C, documented as weaker |
| Packaging | host-level scripts / second `arch=('any')` package | scripts first; a package cannot pull the image at install time |

---

## 9. Cheap experiments (before writing `agent-vm`)

1. **E1 — boot time and idle RSS.** Boot the pinned image, wait for
   `opencode serve`, measure `rss` and time-to-ssh on the host. This one number
   decides coexist vs replace.
2. **E2 — podman with egress closed.** `podman run` a baked image with the nft
   rules on; then `podman pull` and watch it fail. Confirms M4/M5 ordering.
3. **E3 — opencode with a cold catalog cache and no network.** Does it start
   and list models? If not, pre-seeding is a milestone, not a nicety.
4. **E4 — shim against the real provider.** Streaming, tool calls, and a
   request that tries to change the upstream (must be refused).
5. **E5 — host TUI with a directory that does not exist on the host.** Settles
   §5.8 without guessing whether the client `chdir()`s.
6. **E6 — per-run key lifecycle.** Push, destroy, push again with the old key:
   must fail.
7. **E7 — `systemd-run --system --uid=qemu-agent` scope.** Confirm `MemoryMax`
   kills the guest and not the host, and that `skuid` rules see the right uid.

---

## 10. What each path touches (file level, rough)

**Coexist (leading):** this note; `docs/ideas/README.md`; a note in
`containers-vs-os-user.md` that the VM supersedes A1/A2 *for containment
work*; later a new tree outside `packaging/` (`vm/` with
image+cloud-init+unit+nft+shim+relay hooks, scripts wired into `mise.toml`).
`packaging/`, `skybox`, the unit, the sidecar and the tmpfiles fragment are
untouched. No `pkgrel` bump: nothing that ships changes.

**Replace:** delete `packaging/skybox`, `write-sidecar`,
`opencode-agent.service`, `opencode-skybox.tmpfiles`; rewrite `README.md`;
rewrite the `AGENTS.md` principle ("the boundary is the OS user" becomes "the
boundary is the guest") and retire the coding-root and W^X decisions;
`PKGBUILD` loses `depends=('curl' 'jq')` and gains a VM tree it cannot build
offline. `pkgver 2.0.0`.

---

## 11. Recommendation

1. Keep `skybox` as the default; add the guest as the "strong mode" for
   Docker/system-package/untrusted-repo work.
2. Prototype **M0 + M1 only** (boot, ssh, serial, E1). If boot is ~15 s and
   idle ~0.7 GB, continue; if not, the VM is a heavy tool and coexisting is
   settled.
3. Then M3 (relay) and M4 (cache) before M5 (egress) — the relay is the only
   way work leaves the box, and the cache is what makes closed egress livable.
4. Do **not** auto-mirror to GitHub, and do **not** keep a static relay key.
   Those two are the difference between a reviewed channel and a write path
   into your GitHub repo.
5. Write the `AGENTS.md` decision only once M1–M3 have run for real; until
   then this stays an idea.

**Kill criteria:** E1 shows > ~45 s cold boot or > ~1.2 GB idle → coexist, and
the guest is explicitly a heavyweight tool. E3 fails (no offline model
catalog) and cannot be pre-seeded → the shim story needs a mirror, which may
make M5 not worth it. No `/dev/kvm` on the target box → this direction is dead
there; use containers C and say the boundary is weaker.

---

## 12. Open questions

- [ ] Is the motivation containment, Docker support, or host cleanliness? The
      answer changes whether coexist or replace is right. *Default: Docker +
      containment for opaque work → coexist.*
- [ ] Does the guest need *your* toolchain (the reason to use `skybox`) or
      *a* toolchain (the reason to use the image)? If agents keep asking for
      packages the host lacks, that is a point for the VM.
- [ ] How often would you actually reach for it? If it is once a week, boot
      latency is irrelevant; if it is per task, it is the whole design.
- [ ] Is a two-mode maintenance burden acceptable, or should the guest wait
      until it can fully replace the uid path?

---

## 13. Prior art and VMM selection

Captured 2026-11-02, when the requirement became explicit: the agent needs
**Docker/podman, system packages, opaque builds, and possibly a Kubernetes
cluster inside a disposable guest**. A guest that cannot do those is not the
"strong mode" §3 selects.

### 13.1 The shortlist

| Option | What it is | Docker daemon in guest | Pacman |
|---|---|---|---|
| **krunvm** | CLI: OCI image → microVM, libkrun/TSI networking | **No.** Docker-in-Docker unsupported; podman with Docker-compat socket, host networking only | `extra/krunvm`, `extra/krun`, `extra/libkrun` |
| **Brig** | Agent harness: `brig` + `hull` + `hvi` (macOS) / urunc + Cloud Hypervisor (Linux); one OCI image per sandbox | **No by explicit non-goal** | install script; no official package |
| **Firecracker** | AWS microVM VMM: kernel + rootfs + TAPs, no firmware | **Yes, but you build the guest**: dockerd/k3s, init, networking, image pipeline | `extra/firecracker` |
| **Docker Sandboxes (`sbx`)** | Closed-source product: microVM per sandbox, own Docker daemon, host proxy for egress and credentials | **Yes** — that is the product's whole point | AUR `docker-sbx-bin`; not official |
| **QEMU + cloud-init** | This note's design: standard cloud image, KVM, virtio-fs | **Yes**, normal distro install | `extra/qemu-desktop`, `extra/virtiofsd`, `extra/cloud-image-utils` |
| **Cloud Hypervisor** | Rust VMM, smaller than QEMU; virtio-fs/PCI/UEFI; used by Brig on Linux | **Yes**, standard image | AUR `cloud-hypervisor`; not official |

**Decision: stay with QEMU + cloud-init for v1.** It is the official-pacman
option already in the M0/M1 spike, and it gives a normal Debian userland where
`docker`, `podman`, `k3s` and `apt` behave as they do on a host. The image is
the place to add them (§5.1), not the VMM.

### 13.2 Why not Firecracker

Firecracker is not disqualified because it cannot run Docker; BuildBuddy and
`firecracker-containerd` do exactly that. It is the wrong *layer* for a local
dev guest:

- **It is a VMM, not a guest.** You supply kernel, rootfs, init, image build
  and updates. Cloud images and cloud-init are not drop-in; there is no UEFI.
- **No virtio-fs or 9p.** Only virtio-block, virtio-net, vsock, pmem,
  vhost-user-block. Sharing the worktree or cache means a block device, a
  network FS, or a custom vsock protocol — not the live-worktree path this
  design wants.
- **No NAT/DHCP/DNS/bridge.** TAP setup and per-run networking are yours.
- **Minimal devices.** No PCI by default (PCI hotplug is a developer preview),
  no GPU, no nested virtualization. A single-node k3s can boot, but you own the
  image and the networking, and k3s startup dwarfs the 125 ms boot advantage.
- **No agent layer.** No project mount, credential scoping, egress policy,
  session or relay. You would rebuild Brig or Docker Sandboxes around it.

Firecracker's optimizations — sub-125 ms boot, under 5 MiB VMM overhead, high
density — matter for AWS Lambda, Fly.io and E2B, not for a laptop guest where
Docker and k8s startup dominate and compatibility is the constraint. If this
grows into a hosted multi-tenant platform, Firecracker via Kata or
`firecracker-containerd` becomes the right substrate; it is not the first move
here.

### 13.3 What Brig gets right, and why it still does not fit

Brig is the closest *agent-specific* design reviewed:

- one OCI image per sandbox, with an init wrapper and `urunit`, not systemd;
- `brig` (Go) resolves profile, guest home, credentials and policy; `hull`
  pulls the image and starts the VMM; `hvi` is a Rust VMM on
  Hypervisor.framework, with virtio-blk/net/vsock/fs on virtio-mmio and no PCI;
- on Linux it drives `nerdctl` + containerd + `urunc`, booting on Cloud
  Hypervisor;
- a per-sandbox network gateway (gVisor TCP/IP stack, DHCP/DNS) enforces egress
  on `hvi`; nftables on the Linux bridge;
- credentials by name from a keychain, image and boot-asset cosign verification,
  and symlink-safe host writes.

But its non-goals say, in as many words:

> Brig refuses nested containers, and a Docker daemon inside the guest, for
> lack of demand and not on principle.

That is the requirement here. Its Kubernetes and compose work is orchestration
(one sandbox per service), not a Docker host inside one guest. Adopt Brig's
ideas — project-only mount, named credentials, egress outside the guest,
signed images — not its substrate. Brig is Apache-2.0 but pre-1.0; the design
is more settled than the project.

### 13.4 The alternatives, briefly

- **krunvm** is the pacman-native "OCI image → microVM" primitive. It fits
  "run one image with VM isolation", but Docker-in-Docker is unsupported and
  networking is TSI/vsock-based, with host networking only. Not a dev box.
- **Docker Sandboxes** exactly matches this requirement: microVM per sandbox,
  its own Docker daemon, host-side proxy with credential injection and egress
  rules. It is closed source (licence: all rights reserved; local use free) and
  AUR-only. Worth testing as the off-the-shelf comparison, not as the thing to
  vendor.
- **Cloud Hypervisor** is the middle ground if QEMU feels too large: virtio-fs,
  PCI, UEFI, standard images; Brig uses it on Linux. AUR-only, so it cannot be a
  package dependency today.

### 13.5 Consequence for the milestones

- M1 stays QEMU; do not add a second VMM before E1 is measured.
- Add `docker`/`podman` (and a k3s option) to the base image in M2, not to the
  host; the guest's disposable disk is where they belong.
- The negative test "`podman run` works for a baked image; `podman pull` fails"
  (§7) already covers the first half. Add one for `docker`/`k3d` once the image
  carries them.
- Revisit Cloud Hypervisor only if QEMU's boot time or footprint fails E1; it
  changes the VMM, not the architecture.
