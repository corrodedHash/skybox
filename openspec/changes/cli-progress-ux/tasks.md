# Tasks

## 1. VM single-line stage/phase progress (items 1, 4)

- [x] 1.1 Rework `vm/src/ui.rs` with capability gating (`NO_COLOR`, `TERM=dumb`, non-TTY per stream), ANSI `Style`, pure `render_result_line`/`render_live_line`/`format_elapsed` helpers, a live spinner thread, clear/re-render of active line for detail output, and plain single-line fallback. Verify with `cargo test --manifest-path vm/Cargo.toml` unit tests covering color gating, plain fallback, failure lines, elapsed formatting, and flush ordering across a line-buffered stdout model.
- [x] 1.2 Add `Phase`/`Stage` grouping: default `up` collapses to `prepare`/`boot`/`ssh`/`access`, `down` to `prepare`/`stop`/`access`/`cleanup`; `--verbose`/`-v` on `up`/`down` prints every `[n/N] name` line with timing and details; failures name the exact failing stage. Add `vm/src/cli.rs` verbose parsing tests and verify `cargo test --manifest-path vm/Cargo.toml`.

## 2. SSH probe suppression, cloud-init reporting, summary and errors (items 2, 5)

- [x] 2.1 Capture ssh output in `vm/src/ssh.rs` (`vm_ssh_output`, `tail_lines`, `record_probe_stderr` with unit tests); update `wait_for_ssh` to suppress per-poll stderr, show retry attempts as a spinner note, preserve the last non-empty probe stderr tail for timeout diagnostics, report cloud-init completion/failure clearly, and preserve boot-failure diagnostics/hints. Verify with `cargo test --manifest-path vm/Cargo.toml` and source review.
- [x] 2.2 Replace the multi-line VM banners with one concise line, add the compact colored `up` summary (run/domain/alias/ssh/latest/copy/stop/list) with green ready and plain dry-run wording, and route top-level errors through a red `ui::error` preserving existing hints. Verify `cargo test --manifest-path vm/Cargo.toml` and dry-run output inspection.

## 3. Concise CLI image preparation and verbosity (item 3)

- [x] 3.1 Add `crates/skybox-cli/src/progress.rs` (capability gating, `Style`, render helpers, elapsed formatting, spinner, capture/replay/verbose `Reporter` with unit tests covering verbose/quiet success and failure result lines) and wire `images::prepare_image` to it so both modes render one concise `✔`/`✖` line per build/pull with elapsed time, and captured failures replay full captured Podman output before the existing error. Verify with `cargo test --workspace` unit tests.
- [x] 3.2 Add `--verbose`/`-v` root launch flag parsing and `SKYBOX_VERBOSE` handling in `crates/skybox-cli/src/main.rs` (print usage updated; unknown flags still rejected and never forwarded), pass verbosity into `prepare_image`, and extend `crates/skybox-cli/tests/container_sessions.rs` with quiet success, verbose env/flag streaming, quiet and verbose failure log-replay/result-line tests. Verify with `cargo test -p skybox-cli --test container_sessions`.

## 4. Docs, OpenSpec, and verification

- [x] 4.1 Update `README.md` and `vm/README.md` for phased/verbose VM output, summary/dry-run behavior, terminal capability gating (`NO_COLOR`, `TERM=dumb`, non-TTY), quiet image build/pull output with failure replay, `--verbose`/`-v`, and `SKYBOX_VERBOSE`; verify any documented `nu` snippets with `nu --ide-check 100` (or parse-check the touched blocks).
- [x] 4.2 Run `cargo test --workspace`, `cargo test --manifest-path vm/Cargo.toml`, `cargo test -p skybox-cli --test container_sessions`, `./scripts/check-egress`, `cargo fmt --check` (for touched crates where available), and `mise exec -- openspec validate --all --strict`; confirm `skybox vm list` still works and no packaging/release metadata (`packaging/`, version, `pkgrel`) was touched.
