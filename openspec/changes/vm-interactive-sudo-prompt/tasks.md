# Tasks

## 1. Pause live progress around sudo prompt

- [x] 1.1 Add nested suspension support to `vm/src/ui/renderer.rs`, a RAII `ui::suspend_live()` guard in `vm/src/ui.rs`, and wrap `exec::warm_sudo`'s `sudo -v` call with it; cover clear-once suspension, nested guards, output while suspended, resume, and plain-mode no-op with unit tests. Verify `cargo test --manifest-path vm/Cargo.toml` passes.
- [x] 1.2 Document in `vm/README.md` and `README.md` that the live spinner clears and pauses during an interactive sudo prompt and resumes afterward. Verify the docs describe the observable behavior and contain no invalid nushell examples.

## 2. OpenSpec and verification

- [x] 2.1 Add this OpenSpec change with proposal, design (alternatives/reopen), tasks with verification, and the `skybox` delta spec; verify `mise exec -- openspec validate --all --strict` passes.
- [x] 2.2 Run `cargo test --manifest-path vm/Cargo.toml`, `cargo fmt --check` on the touched `vm` crate, and confirm no `packaging/`, version, or `pkgrel` files changed.
