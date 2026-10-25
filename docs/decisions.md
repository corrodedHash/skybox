# Decisions

Why this package is the way it is. Append-only: one `Dn` per decision, oldest
first, never renumbered and never deleted. A reversal is a *new* entry, plus
`**Superseded by:** Dn` added to the head of the old one — that annotation is
the only edit a record may receive.

What ships is `README.md`; work in flight is `commitments.md`; open questions
are `docs/ideas/`. The one-line consequences of these records are the invariants
in `AGENTS.md` — read those before touching the sandbox.

Each record names the version and date it was taken in, so a reader can tell
"was this true when written?" from "is this still true?".

```md
## Dn — <the choice, as a sentence>
**Status:** accepted <date>, `pkgver X.Y.Z` · **Superseded by:** none
**Decision:** what we do, present tense.
**Why:** the two or three reasons that were actually load-bearing.
**Would change if:** the observation that would re-open it.
**Evidence:** commit, measurement, or the idea note that was deleted.
```

---

## D1 — Containment is the OS user and the export, not the systemd hardening

**Status:** accepted at design time · **Superseded by:** none

**Decision:** the agent runs as `opencode-agent` and sees a project only as an
idmapped bind mount. Everything in `opencode-agent.service` beyond that
(`ProtectSystem`, `PrivateTmp`, `RestrictNamespaces`, empty
`CapabilityBoundingSet`, `SystemCallFilter`, …) is defense-in-depth, kept only
while it is free.

**Why:** the kernel decides by uid/gid and by which subtree was exported, so a
bad mount argument fails *safe* — unlike a namespace-based boundary, where the
same mistake (`-v $HOME`, a forwarded ssh-agent) fails *open* with nothing
underneath saying no. The hardening cannot carry that weight anyway: the agent
is explicitly allowed to read/write the export and execute arbitrary programs.
Restrictions that cost real workflows therefore buy nothing.

**Would change if:** someone accepts that the agent may run with the human's
uid. That is the fork in `docs/ideas/containers-vs-os-user.md` (`--userns=keep-id`),
and it requires superseding this *and* rewriting the first sentence of the
README's security model — not discovering the contradiction later.

**Evidence:** `README.md` "Security model"; the MDWE removal (D2) is the first
application of the "only while free" clause.

---

## D2 — `MemoryDenyWriteExecute` stays off

**Status:** accepted 2026-10-04, `pkgver 1.1.0` · **Superseded by:** none

**Decision:** the unit does not set `MemoryDenyWriteExecute`.

**Why:**

- **It is not the boundary** (D1). The agent can `dlopen()` a `.so` it wrote
  into the export — verified under MDWE — and systemd's own documentation
  concedes MDWE is circumventable from any writable filesystem not mounted
  `noexec`.
- **It does not stop code execution**, it stops making writable memory
  executable at runtime (JITs, executable stacks, trampolines). In this threat
  model that buys almost nothing.
- **It broke real tooling**, far from the policy: V8 hard-aborts when a WASM/JIT
  page cannot become executable, and `node --jitless` removes WebAssembly
  entirely; `hk`'s published GNU/BOLT binary has no `PT_GNU_STACK`, so glibc
  treats it as an executable stack and `pthread_create` fails with EACCES; gdb's
  Guile 3 JIT aborts at startup (`GUILE_JIT_THRESHOLD=-1` avoids that one). The
  original check passed only because it exercised the server, never the tools
  the agent is asked to run.

**Rejected:** a per-binary allowlist supervisor that punches a `PROT_EXEC` hole
for `hk`/`gdb`. Neither tool needs executable memory, so it was complexity on
top of an unnecessary restriction — an escape hatch for a rule that should not
exist.

**Would change if:** the agent can execute code from the export but not
otherwise run code. Then W^X would mean something; today it is theatre.

**Evidence:** commit `b1d90dd`.

---

## D3 — The coding root is disk-backed, not the tmpfs `RuntimeDirectory`

**Status:** accepted 2026-10-12, `pkgver 1.1.0` · **Superseded by:** none

**Decision:** the package dir `/var/lib/opencode-agent` (`0750`) holds
`home/` (`0700`, `$HOME`) and `coding/` (`0750`, mount targets, emptied at
every boot by the tmpfiles `D` rule). The sidecar stays alone in
`/run/opencode-agent`.

**Why:**

- **`/run` is tmpfs with a compiled-in cap.** systemd v262 sets
  `size=20%,nr_inodes=800k` for `/run` — 6.1 GiB on the box, shared with
  everything else, and there is no per-unit size knob. Disk is the fix, not a
  bigger tmpfs: a size knob would still burn RAM on `target/` dirs (one Rust
  worktree held ~700 MB).
- **The reboot lifetime is preserved, not lost.** tmpfiles `D` is processed only
  by `systemd-tmpfiles-setup` at boot (`--create --remove --boot`); the daily
  `--clean` does not touch it. `rm_rf` stops at mount points, so it can never
  delete *through* a live export.
- **The home stays private.** Only the parent and `coding/` are shared, so the
  group's job stays "sidecar + coding root" instead of "the home is the shared
  root".

**Rejected:** widening the `0700` home to `0750` and nesting `coding/` inside;
`/var/tmp` + `/tmp` (FHS reboot-survival semantics, and `PrivateTmp` hides host
mounts); `/var/cache` (cache is regenerable, worktrees are not); a bind mount of
`coding/` at the old `/run` path (an extra `.mount` unit for a boundary that
buys little).

**Would change if:** the mount namespace becomes per-project — a container
(D1 superseded, see `docs/ideas/containers-vs-os-user.md`) deletes the coding
root entirely.

**Evidence:** commit `04e8b7c`; `df -h /run` on the box.

---

## D4 — `PKGBUILD`'s `pkgver-pkgrel` is the only version

**Status:** accepted 2026-10-04 · **Superseded by:** none

**Decision:** the package is its own upstream, so `pkgver-pkgrel` *is* the
product version: a behavior change bumps `pkgver` (resetting `pkgrel` to 1), a
packaging-only change bumps `pkgrel`. There is no `rev. N` label. Files outside
`source=()` (README, `AGENTS.md`, `commitments.md`, `docs/`) are not packaged,
so changing only them is not a package change.

**Why:** the old `rev. N` markers had drifted from `pkgver`/`pkgrel`, and Arch
tooling cannot see them, so they were invisible in every artifact anyone
actually installs. A second revision number had no reader.

**Cautionary evidence:** before 2026-10-04 every functional commit bumped
`pkgrel` and left `pkgver` at `1.0.0`, so the behavior version was invisible;
`1.1.0` was the first real one.

**Would change if:** the package splits into several packages, or packaging
moves to a repo separate from the (then upstream) sources.

**Evidence:** commit `2b108fb`.

---

## D5 — A basename collision gets a `sha256[:8]` suffix

**Status:** accepted at design time (idmapped-mount rewrite) ·
**Superseded by:** none

**Decision:** mount at `coding/<basename>`; if that target already holds a
*different* source, mount at `coding/<basename>-<sha256[:8]>` of the realpath.
An empty leftover mountpoint is reused, not treated as a collision. Reuse is
detected by device:inode equality, not by name.

**Why:** the agent-side path is what `skybox` hands to `opencode`, so it appears
in the session/project list a human reads — the common case should be legible.
Hashing the realpath makes the fallback deterministic (same project, same path
across reboots) and it only appears when needed. A fixed suffix on *every* mount
was rejected as noise. Bind mounts carry no source label, which is why
identification is `stat -c '%d:%i'` rather than a `--fsname` equivalent.

**Would change if:** collisions become common enough that one project gets two
paths, or sessions keyed by path start to split.

**Evidence:** `packaging/skybox` (target selection); `README.md` "How `skybox`
decides where to mount".

---

## D6 — Removal keeps the agent home, and leaves exports to the reboot

**Status:** accepted (shipped behavior since `pkgver 1.1.0`) ·
**Superseded by:** none

**Decision:** `pacman -R` stops and disables the unit, removes
`/etc/opencode-agent` and the sidecar, `userdel`s the account (without `-r`) and
deletes `agent-workspace` only if it has no members. It keeps
`/var/lib/opencode-agent` and does **not** unmount live exports; those die at
reboot. `post_remove` prints the `rm -rf` to run if the user wants the dir gone.

**Why:** provider credentials are not reproducible, so deleting them by default
turns an uninstall into a re-onboarding — a surprising and expensive default for
a command users type to "get rid of the package". The shared group has human
members, so removing it while they are in it leaves dangling memberships;
`groupdel`-if-empty is the safe half. The exports were created by `skybox` as
root, not by the package, and the package cannot distinguish a work-in-progress
mount from a leftover — while leaving them is harmless, since `rm_rf` over a
mountpoint fails `EBUSY` rather than deleting through it.

**Rejected:** `userdel -r` (destroys credentials); unconditional `rm -rf` of the
package dir; best-effort `umount` in `pre_remove` (guessing which mounts are
someone's live work).

**Would change if:** the package grows a `--purge` path, or the agent home moves
into a per-user volume where keeping it is not the package's call (D3
superseded).

**Evidence:** `packaging/opencode-skybox.install` (`pre_remove`/`post_remove`).
