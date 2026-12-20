# Spec Delta

## Purpose

Define distribution-neutral runtime diagnostics for preflight and VM
prerequisite checks, and `PATH`-only discovery of the preflight helper tools.

## ADDED Requirements

### Requirement: Distribution-neutral diagnostics

Preflight and VM diagnostics SHALL be actionable and MUST NOT prescribe a
specific distribution's package manager or distribution-specific commands. A
failed check SHALL name the missing prerequisite or tool and the generic file,
capability, or software that provides or fixes it.

#### Scenario: No distribution-specific package commands

- **WHEN** a preflight or VM prerequisite check fails
- **THEN** the diagnostic names the missing requirement and generic repair without a distribution package manager command or distribution-specific user command.

### Requirement: Preflight checks remain enforced

Preflight SHALL keep its existing checks and report all failures at once:
`podman` present and rootless, a positive subordinate UID/GID range for the
user, privileged `newuidmap`/`newgidmap`, and enabled unprivileged user
namespaces. The checks and their pass/fail semantics MUST NOT change.

#### Scenario: All failures reported together

- **WHEN** more than one prerequisite check fails
- **THEN** preflight reports every failed check before refusing to continue.

#### Scenario: Rootful podman refused

- **WHEN** `podman info` reports rootless mode is false
- **THEN** preflight reports that podman is running rootful and refuses to continue.

### Requirement: Preflight repair hints

Failed preflight checks SHALL provide generic repair hints. Hints SHALL advise
installing rootless Podman and making it available on `PATH`, adding a
subordinate UID/GID range for the user in `/etc/subuid` and `/etc/subgid` then
running `podman system migrate`, installing `shadow`/`uidmap` helpers
setuid-root or with `cap_setuid`/`cap_setgid`, or enabling unprivileged user
namespaces for the kernel.

#### Scenario: Missing podman

- **WHEN** preflight cannot resolve `podman`
- **THEN** it reports that podman is not installed or on `PATH` and advises installing rootless Podman and making `podman` available on `PATH`.

#### Scenario: Missing or unreadable subordinate ranges

- **WHEN** `/etc/subuid` or `/etc/subgid` lacks a positive range for the invoking user, or cannot be read
- **THEN** the diagnostic names the missing UID or GID range and advises adding a subordinate range for the user to `/etc/subuid` and `/etc/subgid` and running `podman system migrate`.

#### Scenario: Missing or unprivileged helper

- **WHEN** `newuidmap` or `newgidmap` is missing from `PATH`, not executable, or lacks both setuid-root and the matching file capability
- **THEN** the diagnostic names the helper, the `shadow`/`uidmap` provider, and setuid-root or the required file capability.

#### Scenario: Disabled or unverifiable user namespaces

- **WHEN** unprivileged user namespaces are disabled or cannot be verified
- **THEN** the diagnostic reports the observed kernel state and advises enabling unprivileged user namespaces as appropriate for the kernel.

### Requirement: PATH-only helper and capability-tool resolution

Preflight SHALL resolve `newuidmap`, `newgidmap`, and `getcap` only through
`PATH` and MUST NOT fall back to hardcoded `/usr/bin` or `/usr/sbin` paths.
When no executable helper is found on `PATH`, a non-executable entry with that
name on `PATH` SHALL be reported as not executable. Without `getcap` on
`PATH`, capability probing SHALL be unavailable while a setuid-root helper can
still pass the privilege check.

#### Scenario: Helper outside PATH is not picked up

- **WHEN** `newuidmap` exists only at an absolute path that is not listed on `PATH`
- **THEN** preflight treats `newuidmap` as unavailable instead of resolving the hardcoded path.

#### Scenario: Non-executable helper on PATH is diagnosed

- **WHEN** a file named `newuidmap` exists on a `PATH` directory but is not executable
- **THEN** preflight reports that the file is not executable rather than silently ignoring it.

### Requirement: Distribution-neutral VM missing-tool hints

VM `up` and `down` preflight diagnostics for missing host tools MUST NOT
prescribe a distribution package manager and SHALL name the providing software
or purpose: libvirt for `virsh`/`virt-xml-validate`, QEMU for
`qemu-system-x86_64`/`qemu-img`, cloud-image-utils for `cloud-localds`, passt
for `passt`, and an SSH client for SSH tools. VM lifecycle logic and defaults
SHALL remain unchanged.

#### Scenario: Missing virsh on down

- **WHEN** `skybox vm down` preflight cannot find `virsh`
- **THEN** it fails with a diagnostic naming `virsh` and libvirt without a package-manager command.

#### Scenario: Missing VM prerequisite on up

- **WHEN** `skybox vm up` preflight cannot find a required program such as `qemu-system-x86_64`, `qemu-img`, `cloud-localds`, or `passt`
- **THEN** it fails naming the missing program and the providing software or purpose without a package-manager command.
