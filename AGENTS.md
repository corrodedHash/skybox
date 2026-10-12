# Agent notes

Durable notes for agents (and humans) working in this repo. Design decisions
that would otherwise be re-litigated live here; keep them short, dated, and
with the evidence that settled them.

## Versioning & releases

`packaging/PKGBUILD` is the single source of truth: `pkgver-pkgrel` is the
product version, because the package *is* its own upstream. There is no separate
`rev. N` label — the old design-revision markers were retired on 2026-10-04
(they had drifted from `pkgver`/`pkgrel` anyway, and Arch tooling can't see
them).

The rule is Arch's:

- **A behavior change bumps `pkgver`** — new features, fixes, changed defaults
  (e.g. dropping `MemoryDenyWriteExecute`). Run
  `mise run release --pkgver X.Y.Z`, which resets `pkgrel` to 1.
- **A packaging-only change bumps `pkgrel`** — dependencies, build/install
  hooks, checksum refresh, docs, or comment-only edits to files that ship in the
  package. Run `mise run release`. Note that editing `skybox`/`write-sidecar`
  invalidates `sha256sums`, so such edits still need a package revision — never
  re-cut an existing `pkgrel` silently.

Cautionary example: every functional commit from the start bumped `pkgrel` and
left `pkgver` at `1.0.0`, so the behavior version was invisible. The next
behavior change is the first proper `pkgver` bump.

## Sandbox design decisions

### Principle: the boundary is the OS user, not the seccomp/exec hardening

Containment is `opencode-agent` + the **idmapped bind mount**: the kernel
decides what the agent can touch by uid/gid and the one exported subtree.
Everything else in `opencode-agent.service` (`ProtectSystem`, `NoNewPrivileges`,
empty `CapabilityBoundingSet`, `SystemCallFilter`, …) is *defense-in-depth*.

The agent is already allowed to read/write the export and to execute arbitrary
programs. So extra hardening is worth keeping only while it is free; when it
costs real, non-adversarial workflows it should go. "Nice to have" must not
lose to "annoying to work with."

### Decision: `MemoryDenyWriteExecute` (W^X) is OFF

Removed `MemoryDenyWriteExecute=true` (added in the initial idmapped-mount
design, "verified" 2026-09-24).

Why:

- **It is not the boundary.** The agent can already `dlopen()` and run any code
  it writes into the export — verified: `dlopen()` of a `.so` created in the
  worktree succeeds under MDWE. systemd's own docs add that MDWE is
  circumventable from any writable filesystem not mounted `noexec`.
- **It does not stop code execution**; it stops *making writable memory
  executable at runtime* (JITs, executable stacks, trampolines). In this threat
  model that buys little: the agent already runs code.
- **It broke real tooling.** MDWE makes `mprotect(PROT_EXEC)` and
  `mmap(PROT_WRITE|PROT_EXEC)` fail with EACCES, which surfaces far from the
  policy:
  - **Node/V8**: hard-aborts in `v8::base::OS::SetPermissions`
    (`Check failed: 12 == (*__errno_location ())`) when a WASM/JIT page cannot
    be made executable. The only workaround, `node --jitless`, disables
    WebAssembly entirely (`WebAssembly is not defined`) — so scripts that use
    WASM simply cannot run.
  - **hk**: the published GNU/BOLT binary has **no `PT_GNU_STACK`**, so glibc
    treats it as an executable stack; MDWE then makes `pthread_create` fail
    with EACCES (`tokio: OS can't spawn worker thread: Permission denied`).
    The static musl build has `GNU_STACK RW` and is unaffected.
  - **gdb**: Guile 3's JIT aborts at startup (`allocating JIT code buffer
    failed`); `GUILE_JIT_THRESHOLD=-1` avoids it.
  - **Bun/JSC** is W^X-clean and works either way — which is exactly why the
    original server-only check passed: it exercised the server only, never the
    tools the agent is asked to run.

What stays: `NoNewPrivileges`, `ProtectSystem=strict` + `ReadWritePaths`,
`PrivateTmp`/`PrivateDevices`, `ProtectKernel*`, `RestrictNamespaces`,
`RestrictAddressFamilies`, empty `CapabilityBoundingSet`,
`SystemCallFilter=@system-service`.

If re-enabled, every consumer needs a workaround again (Node `--jitless` kills
WASM; hk → musl asset; gdb → `GUILE_JIT_THRESHOLD=-1` + `ptrace`), which is the
friction that motivated turning it off.

### Decision: coding root is disk-backed, not the tmpfs `RuntimeDirectory`

Moved the coding root off `/run` (2026-10-12, `pkgver 1.1.0`). Layout:

```
/var/lib/opencode-agent/            0750 opencode-agent:agent-workspace  package dir
├── home/                           0700 opencode-agent                 $HOME
└── coding/                         0750 …, flushed at every boot        mounts
/run/opencode-agent/                RuntimeDirectory: server.json only
```

Why:

- **`/run` is tmpfs with a compiled-in cap.** systemd v262 sets
  `size=20%,nr_inodes=800k` for `/run`; on the box that was 6.1 GiB shared with
  everything else, and there is no per-unit size knob (only logind's
  `RuntimeDirectorySize=` for `/run/user/$UID`). Disk is the fix, not a bigger
  tmpfs — a size knob would still burn RAM on `target/` dirs (a single Rust
  worktree held ~700 MB, observed 2026-10-11).
- **Same reboot lifetime, preserved.** tmpfiles.d `D` empties the directory
  when `systemd-tmpfiles` runs with `--remove`; the only such invocation is
  `systemd-tmpfiles-setup.service` at boot (`--create --remove --boot`; the
  daily `--clean` does not touch `D`). `rm_rf` stops at mount points, so it can
  never delete through a live export.
- **Private home kept.** `home/` stays `0700`; only the parent (`0750`) and
  `coding/` are shared, so the group's job stays "sidecar + coding root". The
  no-migration alternative (widen the home to `0750`, put `coding/` inside)
  was rejected: it makes the home itself the shared root.
- **No unit changes needed.** `ReadWritePaths=/var/lib/opencode-agent` already
  covered it; `$HOME` follows the passwd entry (`SetLoginEnvironment`), which
  the `.install` hook updates via `usermod -d`. `RuntimeDirectoryPreserve=yes`
  is now vestigial but harmless.

Rejected: `/var/lib/opencode-agent-coding` (off-convention, one identifier per
package), `/var/lib/opencode-skybox` (a second dir for the same service),
`/var/tmp` + `/tmp` (FHS reboot-survival semantics; `PrivateTmp=true` hides host
mounts), `/var/cache` (cache is regenerable, worktrees are not), and a bind
mount of `coding/` at the old `/run` path (extra `.mount` unit for a boundary
that buys little).

Existing installs migrate in `post_upgrade` (stop → rename home to `home/` →
`usermod -d`) before the service starts; the moves are same-subvolume renames,
so they are instant. The migration is resumable: re-running it (e.g. `pacman -S`
to reinstall) resumes from the last completed step — keyed on the staging dir
and a "package dir holds only `home/`" check — and cannot double-nest `home/`.

### Open: gdb still needs `ptrace`

With MDWE off, gdb *starts*, but `SystemCallFilter=@system-service` omits
`ptrace`, so debugging fails with EPERM. Adding `ptrace`
(`SystemCallFilter=@system-service ptrace`) is a small widening scoped to the
agent's own descendants (`kernel.yama.ptrace_scope=1`). Do it only if
in-sandbox debugging is wanted.

### Rejected: a binary-allowlist exec-memory supervisor

Punching a per-binary hole for `hk`/`gdb` (or a global PROT_EXEC grant) was
rejected: neither tool actually needs executable memory. It was unnecessary
complexity on top of an unnecessary restriction — dropping MDWE is simpler and
covers JS/WASM/JIT/exec-stack consumers at once, without building an escape
hatch.
