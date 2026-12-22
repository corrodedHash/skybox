# Proposal

## Why

The runtime preflight and VM diagnostics currently embed Arch Linux package
manager commands (`sudo pacman -S ...`) and Arch-style `usermod` invocations,
and the preflight helper lookup hardcodes `/usr/bin`/`/usr/sbin` fallbacks.
The behavior contract and Rust binaries are distribution-neutral apart from the
Arch packaging; the repair guidance should not assume the user's distribution
or command set.

## What Changes

- Make rootless Podman preflight failure messages distribution-neutral and
  actionable: install rootless Podman; add subordinate UID/GID ranges for the
  user in `/etc/subuid` and `/etc/subgid` and run `podman system migrate`;
  install the `shadow`/`uidmap` helpers `newuidmap`/`newgidmap` and make them
  setuid-root or grant the matching file capability; enable unprivileged user
  namespaces for the kernel. Remove `pacman`, `usermod`, and example `sysctl`
  commands from error text.
- Resolve `newuidmap`, `newgidmap`, and `getcap` from `PATH` only. Remove the
  hardcoded `/usr/bin` fallback for helpers and the `/usr/bin`/`/usr/sbin`
  fallback for `getcap`; keep the diagnostic that names a non-executable file
  found on `PATH`.
- Keep every preflight check and its pass/fail semantics unchanged: podman
  present, rootless mode, the user's subuid/subgid range, privileged
  `newuidmap`/`newgidmap`, and enabled unprivileged user namespaces.
- Replace `pacman` install hints in `skybox-cli` podman resolution and the
  `vm` crate preflight (`up`/`down`) with generic guidance naming the program
  or package purpose (rootless Podman; libvirt for `virsh` and
  `virt-xml-validate`; QEMU for `qemu-system-x86_64`/`qemu-img`;
  cloud-image-utils for `cloud-localds`; passt).
- **Supersedes/narrows:** no boundary, security, VM lifecycle, packaging, or
  version decisions change. This narrows the presentation of existing
  diagnostics only; Arch-specific installation examples remain in the user
  documentation. Out of scope: changing preflight checks, VM default
  paths/accounts/behavior, install layout, packaging, README install-prefix
  sections, or version/pkgrel bumps.

## Capabilities

### New Capabilities

- `diagnostics`: distribution-neutral runtime preflight and VM missing-tool
  guidance, and `PATH`-only resolution of preflight helper tools.

### Modified Capabilities

- None; existing container session preflight, VM lifecycle, and image
  behavior are otherwise unchanged.

## Impact

- **Code:** `crates/skybox-cli/src/preflight.rs`,
  `crates/skybox-cli/src/podman.rs`, `vm/src/up.rs`, `vm/src/down.rs`, and
  their unit/integration tests.
- **Docs/specs:** this OpenSpec change; no README/packaging changes.
- **No** changes to the sandbox boundary, mounts, bridge/MCP, egress crates,
  session state schema, VM defaults, or packaging version metadata.
