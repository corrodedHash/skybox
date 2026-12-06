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

**Status:** accepted 2026-10-04 · **Superseded by:** D17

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

**Evidence:** `crates/skybox-cli/src/main.rs` (target selection); `README.md`
"How `skybox` decides where to mount".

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

---

## D7 — The test VM is a human-booted QEMU guest reached over ssh

**Status:** accepted 2026-11-03, `vm/` MVP (unpackaged, `pkgver 1.1.0`) ·
**Superseded by:** D8

**Decision:** `vm/bin/vm-up` boots one pinned Debian 13 genericcloud qcow2 as a
transient system unit under `qemu-agent` (KVM, 4G, ssh forwarded to
`127.0.0.1:4097`), renders a per-run NoCloud seed containing a freshly generated
ed25519 public key, and installs the private half plus a `Host vm` block in
`opencode-agent`'s home. The agent works in the guest over `ssh vm`; files move
with `scp`/`rsync`. `vm/bin/vm-down` destroys the overlay and the key.

**Why:**

- **The agent cannot boot it, and that is the point.** Its sandbox hides
  `/dev/kvm` (`PrivateDevices=`) and has no sudo; loosening that is a bigger
  change than the problem. A human-run `vm-up` keeps the skybox boundary
  untouched.
- **A guest is the cheap answer for work the host should not do.** Docker/podman,
  system packages and opaque build scripts want root, and inside the guest root
  is fine. There is no host filesystem to export, no idmap direction and no
  coding root: the overlay is disposable.
- **Cloud-init is the whole provisioning surface.** No image build, no relay, no
  shared folder, no provider or GitHub credential in the box. The only secret
  the agent holds is a per-run ssh key.
- **The MVP deliberately opens guest egress** (needed for `apt` and image pulls)
  and skips the earlier spike's default-deny nft table, relay and LLM shim. It
  is a test box, not a network jail.

**Rejected for now:** virtiofs/9p host shares (copying is enough), a permanent
`opencode-vm@.service` (one human-run boot is fine), running the agent *inside*
the guest (the host-side client/server split stays), and a packaged `vm/`
(`vm/` is not in `source=()`; no `pkgrel` change).

**Would change if:** copying work in and out becomes the bottleneck (add
virtiofs), the guest must run untrusted code with a network boundary (restore
the nft rules), or the agent needs to boot/reboot the guest itself (then expose a
narrow helper, not `/dev/kvm`).

**Evidence:** `vm/bin/vm-up`, `vm/bin/vm-down`, `vm/cloud-init/`, `vm/README.md`;
the earlier M0–M1 spike is on `spike/vm-m0-m1`. The base pin is
`debian-13-genericcloud-amd64-20261103-2651`; its sha512 was checked against
Debian's `SHA512SUMS` and a full download.

---

## D8 — The guest is a libvirt domain, not a hand-rolled QEMU process

**Status:** accepted 2026-11-03, `vm/` MVP (unpackaged, `pkgver 1.1.0`) ·
**Superseded by:** none

**Decision:** `vm up` renders `vm/templates/domain.xml.in` and runs `virsh define`
+ `virsh start` on `qemu:///system` through sudo. QEMU runs as libvirt's own role
account, `libvirt-qemu`. `vm down` powers the guest off, destroys and undefines
the domain, and removes the run dir and the per-run key. No `systemd-run`, no
`qemu-agent` account, no `libvirt` group membership. Everything D7 decided about
the guest itself still holds: disposable overlay on a pinned image, per-run
NoCloud seed and ed25519 key, `ssh vm` for the agent, human-run boot.

**Why:**

- **The third account was the objection, and libvirt already has one.** On this
  host `libvirt-qemu` is `nologin`, has no home, and is a member of `kvm` — the
  exact shape of `qemu-agent`, created by a package the host already trusts.
  Reusing it adds no passwd entry and nothing to maintain, and the guest still
  cannot run as the human (the review gate depends on that).
- **libvirt does what the transient unit was doing, better.** A uid, a cgroup
  (`memtune` soft/hard limits), a lifetime owned by `libvirtd` rather than the
  human's shell, a serial console that is just a file, and one object to delete
  (`virsh undefine`). The launch becomes two `virsh` calls plus a rendered
  domain XML, and that XML is the one place the guest is described. What is
  lost is systemd's `TasksMax`, `Nice` and `OOMPolicy=stop`: the guest kernel
  already contains its own tasks, and `hard_limit` is what protects the host.
- **The host already had the daemon.** `libvirtd.socket` was already enabled on
  this host, so "run a daemon" was not a new cost here (the package does not
  enable it by default, so `vm up` checks and names the command). `sudo virsh`
  needs no `libvirt` group and no polkit rule, and is less privilege than the
  group.
- **passt carries the forward without host network state.** `portForward` on a
  `<interface type='user'>` exists only for the passt backend (libvirt does not
  emit QEMU's `hostfwd` for SLIRP), so the XML sets `<backend type='passt'/>`.
  That costs one more package, but it gives `127.0.0.1:4097 -> :22` with no
  bridge, no dnsmasq, and no root-owned network, and passt itself runs as the
  qemu user.

**Rejected:**

- **`qemu:///session` (run as the human).** Simplest — no sudo at all — but a
  guest escape would hold the human's ssh keys, and the review gate in
  `docs/ideas/vm-boundary.md` §5 assumes the push key never enters the guest's
  blast radius. The spike rejected `--user` for nft `skuid` reasons that no
  longer apply; the blast-radius reason does.
- **Joining the `libvirt` group.** Root-equivalent, and unnecessary when sudo
  already works.
- **Keeping `qemu-agent`.** It works, but it is a second hypervisor account for
  no added boundary.
- **`DynamicUser=yes` or `nobody`.** Both are account-free, but the dynamic uid
  needs a shipped unit template and a state-directory dance to place the
  overlay, and `nobody` is a shared uid that systemd flags. libvirt already did
  this work.

**Would change if:** libvirt is not wanted on the host at all, in which case a
system template unit with `DynamicUser=yes` is the account-free fallback; or
user-mode networking cannot carry the boundary the earlier spike wanted, in
which case the template unit and the nft rules come back together.

**Evidence:** `vm/templates/domain.xml.in` (checked with `virt-xml-validate`),
`vm/src/up.rs`, `vm/src/down.rs`, `vm/README.md`; `/usr/lib/sysusers.d/libvirt-qemu.conf`
(`u! libvirt-qemu ...`, `m libvirt-qemu kvm`); `libvirt-qemu` in
`/etc/passwd` on this host; libvirt 12.9, and `formatdomain.html` documenting
`<portForward>` under the passt backend rather than SLIRP.

---

## D9 — The VM bins are rust-script programs with named stages

**Status:** accepted 2026-11-03, `vm/` MVP (unpackaged, `pkgver 1.1.0`) ·
**Superseded by:** D10

**Decision:** `vm/bin/vm-up` and `vm/bin/vm-down` are Rust scripts run by
`rust-script`, with no build step and no installed binary. Each bin has a `STAGES`
table of named stages (`preflight`, `base image`, `start domain`, …); each stage
is a function over the run context, and the output prints `[n/N] <stage>` plus a
timing line. Configuration, command plumbing and the shared helpers live in
`vm/lib/common.rs`, included by both bins.

**Why:**

- **The stages were already there, but only in comments and variable names.**
  The shell script was one long `set -eu` body with section comments; a failure
  printed the failing command but not which phase it belonged to, and
  `--dry-run` mixed planned commands with prose. The stage table makes the order
  reviewable in one place and the output names the phase.
- **Rust removes the shell's quoting and error-handling traps** without adding a
  package: a `Command` argument vector has no word splitting, `Result` makes
  every `|| die` explicit, and template substitution is `String::replace`
  instead of `sed` with `|` delimiters.
- **`rust-script` keeps the "no build, no install" property.** A compiled binary
  would need a `Cargo.toml`, a build step and an install path; `vm/` is
  deliberately unpackaged (D7). `rust-script` adds one host package, next to the
  `rust` toolchain it already needs.

**Rejected:**

- **Keep POSIX sh.** It works, but the stage structure stays implicit and the
  new stages would add more `if` nesting to a 300-line function.
- **A shared library crate with a path dependency.** Cargo resolves it, but
  `rust-script` caches the script by its own bytes and keeps running the old
  library after an edit. `--force` on each run (the shebang) is the smaller fix;
  duplicating `common.rs` in both bins was the other option.
- **A single `vm` script with `vm-up`/`vm-down` symlinks.** It would avoid the
  include and the forced rebuild, but hides two entry points behind `argv[0]`
  dispatch and makes the bins less obvious.

**Would change if:** `rust`/`cargo` is not acceptable on the host, or
`rust-script`'s compile cost stops being worth it; then the fallback is a small
compiled binary or a return to sh.

**Evidence:** `vm/bin/vm-up`, `vm/bin/vm-down` (stage tables),
`vm/lib/common.rs`; `./vm/bin/vm-up --dry-run` output.

---

## D10 — The VM is one Cargo binary with `up`/`down` subcommands

**Status:** accepted 2026-11-04, `vm/` MVP (unpackaged) · **Supersedes:** D9 · **Superseded by:** D15

**Decision:** `vm/` is a normal Cargo project: one binary `vm` with `up` and
`down` subcommands, dependencies in `Cargo.toml` (clap, anyhow, sha2, tempfile,
…), and the cloud-init/domain templates embedded with `include_str!` and
rendered in-process. The build is `cargo build --release` (or
`mise run vm:build`); `Cargo.lock` is committed and `vm/target/` is ignored.
`vm/` stays unpackaged.

**Why:**

- **`rust-script`'s cache was the problem, not a cost.** It keyed on the
  script's own bytes, so an edit to the included `common.rs` kept running stale
  code unless every invocation passed `--force --debug`. A real crate rebuilds
  when anything changes, once.
- **The work had outgrown scripts.** Argument parsing, `Result` plumbing,
  checksum verification and temp-directory handling were hand-written in
  `common.rs`; clap, `anyhow`, `sha2` and `tempfile` replace them with code the
  compiler and `cargo test` can check.
- **Two entry points are now explicit.** `src/up.rs` and `src/down.rs` own
  their stage tables; a Cargo binary makes the split visible instead of an
  `include!` shared by two scripts. `cargo test` covers id/size parsing, the
  managed ssh block and the templates.
- **Embedded templates keep the binary relocatable** and let the rendered
  domain XML be tested without a host file to find.

**Rejected:** keeping `rust-script` (stale-cache workaround, no tests, a
1k-line "script"); a `vm` wrapper dispatching on `argv[0]` (hides the
subcommands); packaging the binary (still unpackaged, D7/D8).

**Would change if:** `vm/` becomes packaged (then the build and install move
into the PKGBUILD), or the guest grows features that want a library crate
shared with the host.

**Evidence:** `vm/Cargo.toml`, `vm/Cargo.lock`, `vm/src/main.rs`,
`vm/src/up.rs`, `vm/src/down.rs`, `vm/templates/*.in`, `mise.toml`;
`cargo test` and `cargo clippy -- -D warnings` pass.

---

## D11 — The domain keeps a VGA device

**Status:** accepted 2026-11-04, `vm/` MVP (unpackaged) · **Supersedes:** none

**Decision:** `vm/templates/domain.xml.in` declares
`<video><model type='vga'/></video>`, so the guest boots with a VGA BIOS even
though everything else about it is headless (serial console only).

**Why:** libvirt launches QEMU with `-nodefaults`, so a domain without a
`<video>` element has no VGA device and no VGA BIOS. Debian's GRUB sets
`gfxpayload=keep`: immediately after printing `Booting 'Debian GNU/Linux'` it
asks the VGA BIOS for the framebuffer mode, and with none present the call lands
in the empty `0xa0000–0xbffff` hole. The guest dies before loading the kernel —
a triple fault under KVM (observed as ~4 resets/s, no kernel output at all) and
a `#UD` storm under TCG. The old hand-rolled QEMU line did not pass
`-nodefaults`, so QEMU added a default VGA and the same overlay booted; that
difference is what made the failure look like a kernel bug.

**Rejected:** fixing the guest image instead (drop `gfxpayload=keep` or set
`GRUB_TERMINAL=serial`) — the boot would then depend on image details we do not
control and break on the next cloud-image update; dropping `-nodefaults` —
libvirt owns that flag.

**Would change if:** the guest moves to a firmware path that does not use the
legacy VGA BIOS (e.g. EFI/paravirtual), or GRUB is configured to leave the mode
alone. Then the `<video>` element can go, and this record should say why.

**Evidence:** `vm/templates/domain.xml.in`; failed run `20261103-222926-1729`
(`serial.log`: GRUB cycles, no kernel output; `qemu-debug.log`: 168 resets, all
at the power-on state); a TCG repro where adding `-device VGA` boots and
`-vga none` reproduces the failure.
---

## D12 — Capability writes go through a human-owned bridge, not a credential in the sandbox

**Status:** accepted 2026-11-03, `pkgver 1.2.0` · **Superseded by:** none

**Decision:** the agent gets write actions through `skybox-bridge`, a process
the human owns and `skybox --bridge` starts for the session (opt-in, like the
MCP entry). It listens on
`coding/.bridges/<uid>/bridge-<pid>.sock`, accepts only `opencode-agent`'s uid
(`SO_PEERCRED`), and exposes one verb, `open_pr(repo, branch, title, body)`.
One bridge runs per `skybox --bridge` session; several can coexist, and the
shim uses whichever one owns the requested export.
The sandbox side is `skybox-mcp`, a statically-described MCP shim that contains
no credential and no policy and connects lazily. The bridge's allowlist is the
live, idmapped bind-mount table under `coding/`, filtered to sources owned by
the bridge's uid; `remote.origin.url` is snapshotted by `skybox` at export time
because `.git/config` is inside the export and therefore writable by the agent.
Branches must use an allowed prefix, differ from the default branch, and not
already exist on the remote at a different commit. The bridge pushes with argv
only, disables hooks, and never exposes `gh_api(args)` or `git(args)`.

**Why:**

- **The credential stays outside the sandbox** (D1's boundary is the OS user,
  not a wrapper). A PAT or `gh` config in the agent home is usable with `curl`
  regardless of which tool surfaced it; a human-owned process is a second OS
  user boundary, not another guardrail.
- **The mount table is a kernel-backed allowlist.** Creating a mount needs
  root; the agent has no capabilities, and the mount targets are root-created
  in a root-owned coding root (D13), so the set of live idmapped exports is a
  trustworthy record of what the human chose. No registration protocol or
  agent-writable state decides which repositories are in scope.
- **Narrow verbs are the capability surface.** The agent already has arbitrary
  execution inside the sandbox; a `gh` or `git` passthrough would lend it
  arbitrary execution outside. Each verb is a separate policy decision, so the
  first one is the smallest useful write action.
- **The remote must be pinned outside `.git`.** The mount table pins the
  directory but not the remote; the agent can rewrite `.git/config` to push to
  any repository the human's credentials reach. Snapshotting the remote in the
  human-owned bridge directory closes that hole and makes the allowlist mean
  what it says. The snapshot is per export and is refreshed by `skybox`, which
  the human runs.

**Rejected:** a fine-grained PAT in the agent home (exfiltratable, and
repository-wide write); a GitHub App or root broker (still ends with a token in
the sandbox or a root daemon at rest, and needs no human presence); a
`gh`/`git` passthrough (turns a narrow ability into general authority); a
per-agent/per-session token (the shim and agent share a uid, so the agent can
read `/proc/<pid>/environ` or connect to the socket itself); deriving the
remote from `.git/config` at call time (agent-writable).

**Would change if:** a per-capability OS user/server appears (the
`containers-vs-os-user.md` direction), OpenCode grows native per-session host
tool injection or host-socket MCP (the shim disappears), or the policy surface
grows to a CI-like service (a root broker or GitHub App becomes simpler). If
HTTPS remotes become a requirement, add a scoped credential-helper design; do
not move a token into the sandbox.

**Evidence:** `crates/skybox-bridge`, `crates/skybox-mcp`, the bridge setup in
`crates/skybox-cli`, and the deleted `docs/ideas/agent-capabilities.md`. The
original Python bridge and shim were removed after the port. The scope limits (shared agent uid, branch
content, CI) are in `README.md` "Capabilities".

---

## D13 — Mount targets live in a root-owned coding root; only `worktrees/` is agent-writable

**Status:** accepted 2026-11-03, `pkgver 1.2.0` · **Superseded by:** none

**Decision:** `/var/lib/opencode-agent` and `coding/` are mode `0750`, owner
`root:agent-workspace`; `coding/worktrees/` is mode `0750`, owner
`opencode-agent:agent-workspace`. `skybox` creates mount targets directly under
the root-owned coding root. The agent gets its writable scratch space
(worktrees, build dirs) under `worktrees/`. The reserved names `worktrees` and
`.bridges` are never mount targets: a project with either basename gets the
deterministic `sha256[:8]` suffix that a collision gets (D5).

**Why:** the capability bridge treats the live mount table as the allowlist
(D12), and that is only true if a mount target is what it claims to be. The
coding root used to be agent-owned (the agent creates worktrees there), so the
agent could replace `coding/<name>` with a symlink before the human's `sudo
mount`; `mount(8)` follows it, turning a project export into a mount over an
arbitrary host directory. A permission check inside `skybox` cannot close that
race: the agent owns the parent and can swap the entry between the check and
the mount. Making the target parent root-owned removes the ability; the agent's
scratch space moves one level down, where it cannot affect mount targets.

**Rejected:** `[ ! -L "$target" ]` (or an `lstat`/`realpath` check) in
`skybox` — a TOCTOU check on an attacker-writable parent; a root-owned
`.exports/` below the agent-owned coding root — the agent can rename the
`.exports/` entry itself because `coding/` is still writable.

**Would change if:** the mount target moves into a per-project namespace or
container (D1 superseded), or the agent's scratch space moves off this tree.

**Evidence:** `packaging/opencode-skybox.tmpfiles`,
`crates/skybox-cli/src/main.rs`, `README.md` "How the export works". The failure mode is the same class as D1:
a path the agent can write is not a boundary.

---

## D14 — The tools are a Rust workspace whose dependency graph encodes egress

**Status:** accepted 2026-11-03, `pkgver 1.2.0` · **Superseded by:** none

**Decision:** `skybox`, `skybox-mcp` and `skybox-bridge` are binaries in one
Cargo workspace. Remote egress is confined to `skybox-egress`, and only
`skybox-bridge` may depend on that crate. The agent-side `skybox-mcp` and the
human-side `skybox` have no egress dependency: no `skybox-egress`, no HTTP/TLS
crate, no `Command`, and no socket other than AF_UNIX (the shim) or loopback
(the health check). Policy lives in a pure `skybox-policy` crate; the bridge
turns a validated request into an immutable plan and `skybox-egress` turns that
plan into argv. The workspace has separate binaries, not one multicall binary,
so the agent-side process cannot link the egress code even by accident.

**Why:**

- **The Python split was a process boundary with nothing in the code layout
  enforcing it.** A future edit could add a `gh` call to the shim and every
  existing test would still pass. The Cargo graph makes "which binary can cause
  a GitHub request" a property you can review in `Cargo.toml` and check with
  `cargo tree`.
- **The egress surface is the part that must stay small.** D12 already says the
  bridge is not a `gh`/`git` passthrough. One crate that names every remote
  destination, plus one manifest listing each verb's outbound fields, keeps that
  decision visible when a new capability is proposed.
- **Rust removes the interpreter without growing the trust surface.** The
  programs are blocking, line-oriented and stdlib-sized; `git`/`gh` stay
  external, so the package does not gain an HTTP client. `serde_json` also
  replaces the `jq` calls in `skybox`.

**Rejected:** keeping Python (no structural egress check; the split stays a
convention); one multicall binary (the agent-side process would link the egress
code); moving the policy into `skybox-bridge` (it would need a sandbox to test);
rewriting `gh` as an HTTP client (larger attack surface, worse auth parity).

**Would change if:** the shim disappears because OpenCode grows native
per-session host tools (D12's would-change clause), or the egress verbs grow
enough that the executor should be a separate process or service. Neither
changes the rule that agent-side code must not link remote authority.

**Evidence:** `docs/architecture.md`; the Cargo workspace under `crates/`. The
Python shim and bridge it replaced were removed once the Rust binaries passed
the same cases.

---

## D15 — The VM ships as `skybox-vm` and is reached through `skybox vm`

**Status:** accepted 2026-11-05, `pkgver 1.3.0` · **Supersedes:** D10

**Decision:** `vm/` stays a standalone Cargo project outside the root
workspace. On x86_64 the package builds it and installs the binary as
`/usr/bin/skybox-vm`; `skybox vm <up|down> …` dispatches to it by fixed path
(`SKYBOX_VM` is the developer override) before reading the server sidecar, and
`exec`s it so the terminal and signals pass through. `skybox-vm` remains
directly runnable. The guest lifecycle, the per-run key and the human-run rule
are unchanged: the agent still cannot boot it.

**Why:**

- **One command surface without a dependency merge.** The VM is a human-side
  host tool; `skybox` is already the human-side command. Dispatching to a
  sibling binary gives `skybox vm up` the same UX without putting
  `clap`/`anyhow`/`chrono`/`rand`/`which` into the lock that also builds the
  agent-side binaries, and without undoing the workspace split in #11.
- **A packaged feature has to be packaged.** Keeping `vm/` unpackaged meant
  users had to install a Rust toolchain and build from the checkout. Shipping
  it in `opencode-skybox` makes the command real; the runtime tools stay
  optdepends because a user who never boots a guest should not install libvirt.
- **The dispatch is before the sidecar on purpose.** Booting a guest does not
  need `opencode-agent.service`; `skybox vm up` must work with the server down,
  so it cannot run through the export/health-check path.
- **x86_64-only is honest.** The crate hardcodes `qemu-system-x86_64` and the
  amd64 cloud image, while the package also builds `aarch64`. The PKGBUILD
  therefore builds and installs `skybox-vm` only for `x86_64` instead of
  shipping a binary that cannot work.
- **Fixed path, not `PATH`.** As with `skybox-bridge`, the agent's `PATH` must
  not be able to substitute another binary; `SKYBOX_VM` is an explicit
  developer override, not a runtime lookup.

**Rejected:** merging `vm/` into the workspace (undoes #11 and grows the
agent-side lock); one multicall `skybox` that links the VM (the dependency
graph stops telling the truth, the same reason D14 rejects a multicall binary);
a wrapper shell script (same install surface plus an interpreter and a quoting
layer); keeping the VM unpackaged (the command would only work from a
checkout).

**Would change if:** the VM grows aarch64 support (drop the `CARCH` guard and
the amd64/`qemu-system-x86_64` assumptions), the package splits, or the VM
needs a library shared with the host crates (then a workspace member becomes
reasonable).

**Evidence:** `crates/skybox-cli/src/main.rs` (`vm_command`),
`packaging/PKGBUILD` (`CARCH` guard, `vm/` copy, `skybox-vm` install),
`vm/src/cli.rs`, `README.md` "Disposable test VM", `vm/README.md`; D10
annotated.

---

## D16 — `skybox` keeps OpenCode's CLI behind an explicit `opencode` subcommand

**Status:** accepted 2026-11-06, `pkgver 1.4.0` ·
**Superseded by:** D19 (the flag list only; the `opencode` split stands)

**Decision:** plain `skybox` accepts only its own flags (`--bridge`,
`--unmount`, `--help`) and rejects anything else. It mounts the cwd,
health-checks the server, and execs `opencode --server … <agent-side-path>` with
no user arguments. `skybox opencode <args>` execs
`sudo -u opencode-agent -H opencode <args>` in the agent's home, so `auth`,
`mcp`, `models` and similar commands read and write the agent's config and
credentials, not the human's. `skybox vm` remains the same dispatcher.

**Why:**

- **The old implicit pass-through made skybox's CLI a copy of OpenCode's.**
  Every new OpenCode flag became a skybox flag by accident, and the flag list
  was never reviewed as part of skybox.
- **It did not compose with subcommands.** `skybox mcp …` became
  `opencode --server … <target> mcp …`; `mcp` is parsed as a subcommand only
  before the directory positional, so the pass-through did not actually expose
  OpenCode's management commands.
- **The agent config needs an agent-side CLI.** Provider login and MCP
  registration are `sudo -u opencode-agent -H opencode …` today; naming that
  path `skybox opencode` removes the long incantation without moving any MCP
  policy into `skybox` (the bridge stays opt-in, D12).
- **No boundary change.** `skybox opencode` runs as the agent, which is less
  privilege than the human's; it cannot read the human's home or credentials.
  The chat path still injects `--server` and the agent-side path itself, and
  OpenCode rejects `--standalone` together with it.

**Would change if:** OpenCode exposes project commands against an explicit
server through a stable CLI (then `skybox opencode` could forward to the running
agent server instead of running a second CLI), or the agent-side config commands
move behind the server API.

**Evidence:** `crates/skybox-cli/src/main.rs` (`opencode_command`, `parse_flags`,
`exec_opencode`), `README.md` "Agent-side OpenCode commands", the deleted
implicit `args` forwarding.

---

## D17 — The product version lives in the root `Cargo.toml`

**Status:** accepted 2026-11-06, `pkgver 1.5.0` · **Superseded by:** none

**Decision:** `[workspace.package].version` in the root `Cargo.toml` is the
product version. The root workspace crates inherit it; `packaging/PKGBUILD`
derives `pkgver` from it and owns only `pkgrel`, the Arch package revision.
`scripts/release --pkgver X.Y.Z` updates `Cargo.toml` and `Cargo.lock` and
resets `pkgrel`; plain `scripts/release` bumps only `pkgrel`. A Nix flake reads
the same field with `builtins.fromTOML`. The separate `vm/` crate keeps its own
tool version and is not the product version.

**Why:**

- **Two packagers need a version file both can read.** Nix reads TOML natively;
  parsing the bash `PKGBUILD` from a flake would be brittle, while Cargo is
  already the source of truth for the Rust workspace.
- **The version is finally useful to the programs.** `skybox --version` and the
  MCP `serverInfo.version` can use `CARGO_PKG_VERSION` directly instead of a
  build-time injection or an "unversioned" placeholder.
- **One source remains one source.** D4's target was the drifting `rev. N`
  marker and a stuck `pkgver`, not the PKGBUILD specifically. Moving the
  canonical value to a machine-readable manifest keeps the single version while
  letting both Arch and Nix consume it.

**Would change if:** the Cargo workspace stops being the primary artifact, a
non-Rust component needs an independent release cadence, or a packager cannot
read the manifest at build time; then a neutral `VERSION` file or per-artifact
versions would be the better split.

**Evidence:** this change, D4, `scripts/release`, `packaging/PKGBUILD`,
`crates/skybox-cli/src/main.rs` (`--version`), and
`crates/skybox-mcp/src/main.rs` (`serverInfo.version`). The Nix flake is not in
the tree yet; the decision records the source it will read.

---

## D18 — Several VM runs are independent, with one lifecycle lock

**Status:** accepted 2026-11-06, `pkgver 1.6.0` · **Superseded by:** none

**Decision:** `skybox vm up` may boot more than one disposable guest. Each run
gets its own registry entry (`$XDG_STATE_HOME/opencode-vm/vms/<id>.json`), key,
`known_hosts`, `Host vm-<id>` ssh block, and ssh port (the first free port from
`VM_SSH_PORT`, unless `--port` is explicit). `Host vm` remains a convenience
alias for the newest ready run. `skybox vm list` reconciles the registry, run
directories and libvirt domains; `skybox vm down <id>` stops one and
`--all` stops every run. With exactly one run, plain `down` still works; with
several it refuses and names the IDs. `up` and `down` take one blocking flock
around registry, port, base-image and agent-config changes, so boots serialize
even though the guests run concurrently.

**Why:**

- **The libvirt side was already multi-guest; the agent side was not.** A shared
  key, one `Host vm` block and one `last-id` meant a second boot silently stole
  the first guest's access, and stopping the newest could orphan an older one.
  Per-run keys and aliases keep the original blast-radius property (one guest's
  key cannot open another) while making every run addressable.
- **A single fixed port made the second boot a manual coordination problem.**
  Allocating and recording the port before `virsh start` removes the collision,
  and recording it means `down <id>` does not have to guess.
- **Losing an update is worse than booting one at a time.** Two `up`s rewriting
  the agent's ssh config would drop one block; two port checks would both pass
  before either guest listened. One lock around the shared state is smaller
  than making every write idempotent in the face of a concurrent writer.
- **A registry is an index, not a second authority.** The run directory,
  `meta.env` and libvirt still describe the guest; `list` shows legacy runs
  without registry entries, and `down` can still clean them.

**Rejected:** a shared key or one `Host vm` repointed at the newest guest (the
limitation this replaces); per-guest network namespaces or a bridge (passt's
per-domain loopback forward already gives isolation without host network
state); a scheduler/daemon for VM counts (a human-run CLI with a lock is enough
for the current scale); deleting the files of a run whose libvirt state cannot
be queried (D8's "do not delete a guest that may still run" rule still wins).

**Would change if:** the number of concurrent guests grows enough that a
human-run lock and manual `--all` become a bottleneck, the agent needs to boot
guests itself (then a narrow helper, not `/dev/kvm`), or a shared
folder/relay replaces per-guest ssh access.

**Evidence:** `vm/src/state.rs` (records, lock, port allocator), `vm/src/access.rs`
(per-run ssh blocks), `vm/src/list.rs`, `vm/src/up.rs` / `vm/src/down.rs`
(`reserve`, `agent_access`, `--all`), `vm/README.md`, `README.md` "Disposable
test VMs".

---

## D19 — Exports are listed and closed by subcommand, not a flag

**Status:** accepted 2026-11-11, `pkgver 1.7.0` · **Superseded by:** none

**Decision:** `skybox list` prints every live idmapped mount under the coding
root, one project per line: the coding-root name (the agent-side path) and the
host source when the mount table lets us rebuild it. `skybox unmount` closes the
current directory's export; `skybox unmount <project>` closes one named by that
list, by an agent-side path under `coding/`, or by the host project path.
`--unmount` is gone. `--bridge`, `--help` and `--version` stay flags.

**Why:**

- **The mount table is already the registry.** D5/D12 make the set of live
  idmapped mounts the authoritative list of exports; a list command can read
  it without adding a state file that would go stale after an external umount
  or a reboot. Rebuilding the source path is best-effort and only labels the
  entry; the mountpoint is the handle.
- **Closing a project required standing in it.** The flag derived the target
  from the cwd, so a human with several exports had to remember each path; a
  name from the same command that listed it is the shortest correct handle.
  Paths remain accepted because that is how the mount was created.
- **A subcommand composes.** `--unmount` could not take a project without
  inventing argument parsing beside the other subcommands, and `skybox list`
  had no flag-shaped home. Keeping the old flag as an alias would leave two
  spellings for the same action.

**Rejected:** a `.exports/` registry in the coding root (the agent can rename it,
the same reason D13 rejects agent-writable state, and it duplicates the mount
table); `skybox unmount --all` (a human has to name the export they mean; the
caller can loop over `skybox list`); keeping `--unmount` as a deprecated alias
(two spellings, and the flag cannot express a project without ambiguity).

**Would change if:** exports stop being kernel mounts (D1 superseded), or an
export grows another lifecycle state that the mount table cannot express.

**Evidence:** `crates/skybox-cli/src/main.rs` (`list_command`,
`unmount_command`, `resolve_unmount_target`), `crates/skybox-policy/src/export.rs`
(`live_exports`), `README.md` "How `skybox` decides where to mount",
`commitments.md` `1.7.0`.

---

## D20 — Worktree guidance is in the tool text, and live exports are a read-only MCP resource

**Status:** accepted 2026-11-12, `pkgver 1.8.0` · **Superseded by:** none

**Decision:** `open_pr`'s description and its `repo`/`branch` parameter text say
that `repo` is the agent-side path of a live export, not the remote repository,
and that a worktree under `coding/worktrees/<name>` is not an export: pass the
exported main checkout as `repo` and the worktree's branch as `branch`. A
refusal for a path under `coding/worktrees/` appends that hint, naming the
exported checkout when the worktree's `.git` file resolves through the mount
table; the shim surfaces the hint instead of replacing it with its generic
not-exported message. The shim also serves one read-only MCP resource,
`skybox://exports`, listing the live exports (name, agent-side path, host
source when resolvable) from its own mount table.

**Why:**

- **The convention and the documentation disagreed.** The repository asks agents
  to develop in `coding/worktrees/<name>` (D13), but `repo` was described as
  "usually the current workspace". An agent following the convention therefore
  had to inspect the bridge or run `git show-ref`/`git remote -v` to learn the
  mapping.
- **The mount table is already the export registry.** D19 makes it the source
  for `skybox list`; the shim can read the same table in its own namespace, so
  discovery needs no state file, no bridge and no new authority.
- **A resource keeps D12 intact.** Discovery is read-only and contains no
  credential. It is not a tool and adds no verb: the only write path stays
  `open_pr` through the human-owned bridge.

**Rejected:** a second tool for listing exports (it would enlarge the tool
surface for a read that MCP resources already express); teaching the shim to
read `skybox list` by running the CLI (a `Command` in agent-side code, D14);
adding an agent-writable export registry (D13 rejects state the agent can
replace, and it would go stale against the mount table).

**Would change if:** the exports stop being kernel mounts (D1 superseded), the
agent's mount namespace stops showing them, OpenCode drops MCP resources, or a
read resource would need data the agent must not see.

**Evidence:** `crates/skybox-types/src/lib.rs` (manifest text),
`crates/skybox-policy/src/export.rs` (`worktree_hint`), `crates/skybox-mcp/src/main.rs`
(`ExportSource`, `resources/read`), their tests, and `README.md` "Capabilities".
## D21 — Issues are fixed read/create verbs, not a `gh` passthrough

**Status:** accepted 2026-11-12, `pkgver 1.9.0` · **Superseded by:** none

**Decision:** the bridge adds `list_issues(repo, state?, limit?)`,
`get_issue(repo, number)` and `create_issue(repo, title, body)`. All three
resolve `repo` through the same live-export allowlist and use the GitHub SSH
remote `skybox` recorded at export time; they run `gh issue list/view/create`
with argv only, a fixed `--json` field set, and the issue body on stdin.
`gh --repo` needs only `owner/repo`, so these verbs never read `.git/config` and
cannot be redirected by editing it. The MCP shim forwards the requested tool
name from the manifest instead of hard-coding `open_pr`.

**Why:**

- **The boundary does not change.** Reading and filing issues is the same class
  of capability as opening a PR: the agent describes an action, the human-owned
  process performs it with the human's credentials, and the live mount table
  plus the recorded remote decide scope (D12).
- **Fixed verbs preserve the review property.** A `gh issue` passthrough would
  lend the agent arbitrary GitHub authority outside the sandbox, exactly what
  D12 rejects for `gh_api(args)`. Three verbs with closed argument schemas and a
  fixed JSON field list keep each outbound field a manifest decision.
- **Reads are marked read-only.** `list_issues` and `get_issue` carry
  `readOnlyHint`, so a client can treat them as inspection rather than a write;
  `create_issue` is the only one that posts. The state/limit filters bound how
  much a read pulls back.
- **One manifest drives both sides.** The shim, the bridge dispatch and the
  documentation use `skybox_types::CAPABILITIES`; the bridge rejects a name the
  manifest does not declare before it validates any arguments.

**Rejected:** a `gh_api(args)` verb (arbitrary authority); deriving the
repository from `.git/config` at call time (agent-writable, D12); accepting
HTTPS remotes for the issue verbs while `open_pr` remains SSH-only (one recorded
remote is simpler; a scoped credential-helper design is the prerequisite for
HTTPS, D12); labels, assignees and comments on creation (each is another
outbound field, add it deliberately).

**Would change if:** HTTPS remotes become supported, the issue surface grows to
labels/assignees/editing (more manifest fields and policy), or GitHub Projects
(v2) is wanted — project items need the project owner/number recorded by
`skybox`, not just the repository slug.

**Evidence:** `crates/skybox-types/src/lib.rs` (manifest), `crates/skybox-policy/src/issue.rs`,
`crates/skybox-egress/src/lib.rs` (`issue_list`, `issue_view`, `issue_create`),
`crates/skybox-bridge/src/main.rs` (dispatch), `README.md` "Capabilities",
`crates/skybox-egress/tests/fake_tools.rs`.

---

## D22 — `open_pr` takes an optional base branch, any existing branch on the recorded remote

**Status:** accepted 2026-11-27, `pkgver 1.10.0` · **Superseded by:** none

**Decision:** `open_pr` accepts an optional `base`. Without it the target is the
default branch, as before. With it, the name must pass the same ref-safety and
`git check-ref-format --branch` checks as a head, differ from `branch`, and
exist as a head on the recorded remote (`git ls-remote --heads`); the bridge
never pushes it. The head-branch prefix rule does not apply to a base, and the
default branch is a valid base. `pr_list` filters on `--head` and `--base`, so
the same head can have one reused PR per target. `base` is copied to the audit
record; it is not stored anywhere else.

**Why:**

- **Stacks need the target at creation time.** The bridge already pushes a
  branch and creates one PR; without `base`, every PR targets the default
  branch and a child can only be retargeted later by a human. That is not a
  supported agent workflow.
- **It is not new scope.** A PR only proposes a merge: it does not write the
  base branch, and GitHub requires the base to exist already. The remote is
  still the one recorded at export time and the agent already has push access
  to create the head there. Branch protection and human review remain the gate
  on what lands.
- **The prefix rule is about the pushed ref, not about review destinations.**
  It keeps agent-created heads named for review. Applying it to bases would
  block legitimate stacks off `develop` or a release branch without protecting
  anything: the base is never written by the bridge.
- **Idempotence has to include the base.** An open PR for the same head but a
  different target is not the requested PR. Filtering the list on both fields
  keeps a second call with the same target returning the same URL and lets a
  different target create its own PR.

**Rejected:** restricting bases to the allowed prefixes (no security gain, and
it blocks stacks off non-prefixed branches); accepting a commit SHA or a full
`refs/...` as `base` (`gh --base` names a branch; the existence probe would
miss it); remembering a parent PR and retargeting it (`gh pr edit`, state, and a
second write verb); creating a whole stack in one call (each push and PR is a
separate audited capability call).

**Would change if:** GitHub stops retargeting children when the base branch is
deleted, stacked PRs need atomic multi-PR operations, or branch protection
differences make arbitrary existing bases unsafe in practice.

**Evidence:** `crates/skybox-types/src/lib.rs` (manifest, `Field::Base`),
`crates/skybox-policy/src/branch.rs` (`validate_base`),
`crates/skybox-egress/src/lib.rs` (`ls_remote_branch`, `pr_list`, `pr_create`),
`crates/skybox-bridge/src/main.rs` (`open_pr`, audit), `README.md`
"Capabilities", `crates/skybox-egress/tests/fake_tools.rs`, the bridge
fake-tool tests.

---

## D23 — The chat client is a child, so terminal cwd tracking stays on the host path

**Status:** accepted 2026-12-06, `pkgver 1.11.0` · **Superseded by:** none

**Decision:** `skybox` spawns `opencode` and waits instead of `exec`ing it. The
`skybox` process stays the terminal's foreground process-group leader; its cwd
is the human's project directory, while the client `chdir()`s into the export.

**Why:**

- **New-window cwd is the foreground process group.** Alacritty's
  `SpawnNewInstance` (`Ctrl+Shift+N`) reads `/proc/<pgid>/cwd` for the group
  leader. After `exec`, that leader *was* OpenCode in the read-only agent-side
  mount, so a new window opened somewhere the human could not write.
- **The client's `chdir()` is load-bearing.** OpenCode must operate on the
  agent-side path; changing what it receives would break the server-side path
  contract. A parent that keeps the host cwd separates the two facts without
  touching that contract.
- **`exec` was only an optimization.** Nothing required the same PID: the bridge
  already keys off `skybox`'s PID, which does not change when it stays alive,
  and terminal signals reach the whole foreground group.

**Rejected:** `window.working_directory` in Alacritty (global, and loses "open
where I am"); emitting OSC 7 from a wrapper (Alacritty uses `/proc`, not the
terminal's notion of cwd); making the client keep the host cwd (it would send
paths the agent cannot resolve); patching the client or the terminal.

**Would change if:** terminal clients stop deriving new-window cwd from the
foreground process group, or OpenCode stops `chdir()`ing into its directory
argument.

**Evidence:** `crates/skybox-cli/src/main.rs` (`run_opencode`,
`ignore_terminal_interrupts`), `README.md` "Components".

---

## D24 — PR updates are scoped by provenance, and `allow-pr` is the human's grant

**Status:** accepted 2026-12-06, `pkgver 1.12.0` · **Superseded by:** none

**Decision:** `open_pr` may fast-forward a branch when the remote head is the
commit the bridge last pushed, or when the branch is the head of an open PR the
human explicitly granted with `skybox allow-pr <number> [project]`; every push
is non-force. A new `edit_pr(repo, number, title?, body?, base?)` edits only a
PR the bridge opened, or one the human granted. The bridge records pushed
commits and opened PRs, and `allow-pr` records grants, in the human-owned state
directory `$XDG_STATE_HOME/skybox` (`0700`, files `0600`). `allow-pr --list` and
`--remove` list and revoke grants. A grant permits `edit_pr` and non-force
fast-forward pushes to that PR's head; it never permits a force-push or the
default branch (read from `git ls-remote --symref <recorded-remote> HEAD`, not
from the export's writable `origin/HEAD`). A granted branch is deliberately
**not** recorded as bridge-owned, so revoking the grant removes the push
authority.

**Why:**

- **Provenance is enforceable; a session is not.** The agent and the MCP shim
  share the `opencode-agent` uid, the agent can connect to the bridge socket
  directly, and every bridge accepts any process with that uid. A request field
  claiming a session or a bot is self-asserted. The bridge *can*, however,
  remember which branches it pushed and which PRs it created, because it is the
  only process that can write to the remote. D12 already rejects per-session
  tokens for exactly this reason.
- **The old "different commit" rule was both too strict and too weak.** It
  refused a second push to the bridge's own branch, so an agent could never
  update its PR; relaxing it to any branch at all would let the agent append to
  a human's branch. Remembering the pushed commit keeps the useful half
  (fast-forward the branch the bridge created) and refuses the rest. The grant
  is the second, explicit half: the human names a PR whose branch the agent may
  also append to. The push is non-force, so even a stale record or a grant
  cannot rewrite history.
- **Metadata edits are a separate capability from pushing.** `gh pr edit` can
  retitle any PR the human can see; `gh_api(args)` would be unbounded authority
  (D12). A fixed verb with closed fields, a fixed JSON read, an open-state
  check, a same-repository check and a recorded-remote lookup makes each
  outbound field reviewable, the same reasoning as D21/D22.
- **A durable, revocable grant is the "must be accepted" mechanism.** A
  per-call approval queue would need a TTY the detached bridge does not have and
  would turn every edit into a prompt. An explicit `allow-pr` is the human
  accepting *that PR* once, for both its metadata and non-force appends to its
  head branch, and it can be revoked. The state is in the human's home, so the
  agent cannot grant itself anything; `.git` is inside the export and
  agent-writable, and `coding/.bridges/` is cleared at boot. Revocation works
  because a granted branch never becomes a bridge-owned push record: the grant
  is checked on every push.
- **The state directory must persist, the bridge directory must not.** A
  provenance record that dies at reboot would make every PR un-updatable until
  the human recreated a branch. `$XDG_STATE_HOME/skybox` survives; the socket,
  origin snapshot and audit log stay under `coding/.bridges/<uid>/` and remain
  per-boot. A failed record write fails safe: the next update sees a stale
  commit and refuses rather than writing an unproven branch.

**Rejected:** session- or bot-scoped PR permissions (not expressible: shared
uid, direct socket, no session identity); a repository-wide `gh pr edit` or
`gh_api(args)` verb (arbitrary authority); per-call human approval through the
bridge (no TTY, and the grant already expresses acceptance); letting a grant
force-push or push the default branch (a grant is non-force appends to one
branch); storing provenance or grants in `.git` (agent-writable) or
`coding/.bridges/` (cleared at boot); allowing a branch update whenever the
local commit descends from the remote head (that would let the agent append to
a human's branch without the human granting it); making a granted branch
bridge-owned so a revocation leaves a push record behind.

**Would change if:** a per-session OS user/server appears (the
`containers-vs-os-user.md` direction), GitHub grows per-PR credentials, or a
human-facing approval channel on the bridge becomes cheap enough to use per
call. Then the provenance record and the grant could shrink to a narrower
authority instead of replacing it.

**Evidence:** `crates/skybox-types/src/lib.rs` (`EDIT_PR`), `crates/skybox-state`
(`push`, `pr`, `allow` records), `crates/skybox-policy/src/pr.rs` and
`branch.rs` (`validate_granted_branch`), `crates/skybox-egress/src/lib.rs`
(`pr_view`, `pr_edit`, `pr_list_head`, `ls_remote_branch_at`),
`crates/skybox-bridge/src/main.rs` (`open_pr` update, `granted_pr`, `edit_pr`),
`crates/skybox-cli/src/main.rs` (`allow-pr`), `README.md` "Capabilities", the
fake-tool, grant-flow and state tests.
