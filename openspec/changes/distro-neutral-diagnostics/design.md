# Design

## Context

`crates/skybox-cli/src/preflight.rs` validates the rootless Podman
prerequisites and returns all failures at once with repair hints. Those hints
currently name Arch package commands (`sudo pacman -S ...`) and `usermod`
flags, and `helper` probes `/usr/bin/<helper>` plus `/usr/bin/getcap` and
`/usr/sbin/getcap` when they are not on `PATH`. `podman_binary` and the `vm`
crate preflight similarly print `pacman` install commands. The checks
themselves (rootless mode, subuid/subgid ranges, `newuidmap`/`newgidmap`
setuid/file-capability privilege, unprivileged user namespaces) and the VM
lifecycle are correct and stay unchanged.

## Goals / Non-Goals

**Goals:**

- Every runtime diagnostic is distribution-neutral and names the required
  capability or purpose instead of a distribution-specific package manager
  command.
- Helper discovery is `PATH`-only: no hidden `/usr/bin` or `/usr/sbin`
  fallbacks either enrich or break resolution.
- Preserve all check semantics, pass/fail conditions, and refusal-before-state
  ordering.

**Non-Goals:**

- Changing what preflight checks are required or how privilege is verified.
- Changing VM defaults, accounts, paths, or lifecycle behavior.
- Removing Arch installation examples from `README.md`/`vm/README.md`.
- Touching packaging, install layout, versions, or `pkgrel`.

## Decisions

### 1. Neutral repair hints with named tools and files

Preflight and VM messages name the tool purpose and, where useful, the generic
tool/package family (`shadow`/`uidmap`, `libvirt`, `QEMU`,
`cloud-image-utils`, `passt`) plus concrete file names or the generic action
(edit `/etc/subuid` and `/etc/subgid`, then `podman system migrate`; make
helpers setuid-root or grant `cap_setuid`/`cap_setgid`; enable unprivileged
user namespaces for the kernel). They do not embed package-manager commands or
flag syntax of one distribution. `README.md` keeps Arch examples for Arch
users; diagnostics are what every user sees regardless of install source.

**Alternatives considered:** keep `pacman` commands in error hints because
the package is Arch-only now — rejected because the preflight covers generic
rootless Podman setup and the Arch package may not be the only install path;
detect the distribution/package manager at runtime — rejected as extra parsing,
fragility, and new host probing for pure display text; print only terse
"check requirements" messages — rejected because actionable repair hints are
an existing UX contract.

**Reopen if:** skybox explicitly gains distribution-specific setup commands
as part of its product surface, or user testing shows generic hints are not
actionable enough.

### 2. `PATH`-only helper and `getcap` lookup

`newuidmap`, `newgidmap`, and `getcap` are resolved through `find_in_path`
only. When no executable helper is found, scan `PATH` entries for a
non-executable file with that name to report `... is not executable`; do not
probe fixed system directories. `getcap` is an optional privilege detector: if
it is not on `PATH`, a helper can still pass only via its setuid-root bit.

**Alternatives considered:** keep `/usr/bin` fallback as a convenience —
rejected because it bakes a filesystem layout assumption into diagnostics and
makes tests/behavior depend on host packages outside `PATH`; check `/usr/sbin`
as well — same reason. Reopen if helper binaries are ever shipped at a
non-`PATH` location by design.

### 3. VM hints describe the providing software

`vm` preflight hints say `install libvirt (provides virsh)` and similarly for
QEMU, cloud-image-utils, passt, and an SSH client. Check logic and error shape
(`<program> not found — <hint>`) are unchanged.

**Alternatives considered:** package-name-only hints (`install qemu-base`) —
rejected because package names differ across distributions; vague "install
required tools" — rejected for losing which component provides each binary.

## Risks / Trade-offs

- Generic hints omit copy-paste install commands; users must map a named
  component to their package manager. Accepted in exchange for neutrality; the
  README retains concrete examples.
- Removing `/usr/bin` fallback could surface a helper as missing if a user has
  an unusual `PATH` that omits its install directory. This is intended: the
  fix is to have the helper directory on `PATH` (matching how `skybox` is
  invoked).
