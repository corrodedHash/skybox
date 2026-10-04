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
