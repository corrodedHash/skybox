# Tasks

## 1. Preflight diagnostics and PATH-only lookup

- [x] 1.1 Make `crates/skybox-cli/src/preflight.rs` error messages distribution-neutral: remove `pacman`, `usermod`, and example `sysctl` commands; advise installing rootless Podman, adding subordinate UID/GID ranges in `/etc/subuid` and `/etc/subgid` then `podman system migrate`, installing `shadow`/`uidmap` helpers with setuid-root or `cap_setuid`/`cap_setgid`, and enabling unprivileged user namespaces as appropriate for the kernel. Verify unit tests assert neutral guidance and absence of distro commands for every failure mode.
- [x] 1.2 Make preflight helper and `getcap` lookup `PATH`-only in `preflight.rs` (no `/usr/bin` or `/usr/sbin` fallbacks), keep reporting non-executable files found on `PATH`, and keep all pass/fail checks unchanged. Verify preflight unit tests and fake-Podman container session tests pass.
- [x] 1.3 Replace the `pacman` install hint in `crates/skybox-cli/src/podman.rs` with generic install-rootless-Podman guidance. Verify with source grep and `cargo test -p skybox-cli`.

## 2. VM diagnostics

- [x] 2.1 Replace `pacman` install hints in `vm/src/up.rs` and `vm/src/down.rs` with generic hints naming libvirt, QEMU, cloud-image-utils, passt, and SSH client providers while leaving checks/defaults unchanged. Verify `grep` finds no `pacman` in runtime `vm/src` messages and `cargo test --manifest-path vm/Cargo.toml` passes.
- [x] 2.2 Search `crates/` and `vm/src` for remaining runtime `pacman`, `usermod`, or hardcoded `/usr/bin`/`/usr/sbin` fallback assumptions in error messages and fix any in scope. Verify grep finds none in runtime diagnostics.

## 3. OpenSpec and verification

- [x] 3.1 Add this OpenSpec change with proposal, design (alternatives/reopen), tasks with verification, and `diagnostics` delta spec. Verify `mise exec -- openspec validate --all --strict` passes (or report missing node/openspec).
- [x] 3.2 Run `cargo test --workspace` and `cargo test --manifest-path vm/Cargo.toml` in the worktree; verify all tests pass and changed files are rustfmt-clean without reformatting unrelated files.
