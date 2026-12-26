# Proposal

## Why

The VM lifecycle and image-preparation output is verbose and inconsistent: each
VM stage prints two lines (`[n/N] stage` plus a timing detail), the top banner
repeats run/domain/alias, SSH probes leak `kex_exchange_identification` stderr on
every poll while booting, and a fully cached `podman build` prints its full STEP
log and duplicate tagging lines. Users asked for more color, spinners, and
reduced clutter, with image build output matching the VM output.

## What Changes

- **Single-line VM stage/phase progress:** `skybox vm up` and `skybox vm down`
  show a live spinner with current stage/phase and elapsed time while running,
  then overwrite that line with a green `✔` (or red `✖` on failure) result and
  elapsed time. Detail lines printed during a stage clear and re-render the
  spinner line.
- **Collapsed phases with `--verbose`:** default `up` collapses the 11 stages
  into `prepare`, `boot`, `ssh`, `access`; `down` uses `prepare`, `stop`,
  `access`, `cleanup`. `--verbose`/`-v` shows every `[n/N] name` stage with
  timing and detailed output. Failures always name the exact failing stage.
- **Quiet SSH probes and clear cloud-init status:** probes capture/ignore ssh
  stderr and show retry attempts as an unobtrusive spinner note; the last probe
  stderr lines print only if boot times out. Cloud-init wait completion or
  failure is reported with the guest still usable on failure.
- **Concise summary and errors:** replace the multi-line VM banner with one
  concise line, keep the run id in the summary/errors, and end `up` with a
  compact colored summary (run, domain, alias, ssh, latest alias, copy/stop/list
  commands). Dry-run never prints a misleading ready line. Errors are concise
  red lines with the existing actionable hints; detail logs appear only with
  `--verbose` or on failure.
- **Quiet image preparation with `--verbose` / `SKYBOX_VERBOSE`:** `skybox`
  captures `podman build`/`podman pull` output by default and prints one concise
  colored `✔`/`✖` status line per build or pull (label, tag/reference, elapsed
  time), matching the VM presentation. Failure replays the full captured Podman
  output before the existing error and keeps the same exit code. Add
  `--verbose`/`-v` to the root launch flags and honor `SKYBOX_VERBOSE` (truthy
  `1`/`true`/`yes`/`on`) for all commands including `skybox opencode`; unknown
  flags are still rejected and never forwarded to OpenCode.
- **Plain fallback:** non-terminal output, non-empty `NO_COLOR`, and `TERM=dumb`
  disable ANSI color, spinner animation, and carriage-return line overwrites;
  results use plain `✔`/`✖` lines.
- Update `README.md`, `vm/README.md`, and behavior specs; add unit and fake-Podman
  integration tests.

## Decisions

- No existing decision is superseded or narrowed. D1/`keep-id`, the container
  boundary and mounts, D12/D21/D22 bridge authority, D14 (no egress/HTTP stack in
  `skybox-cli` or process I/O in `skybox-mcp`/`skybox-policy`), D17 version
  source, and the VM human-run/guest invariants remain unchanged. Output changes
  add no dependencies to either Cargo project.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `skybox`: VM lifecycle terminal presentation (single-line phase/stage
  results, `--verbose`, SSH probe suppression and timeout diagnostics,
  cloud-init reporting, summary/dry-run/error wording, terminal capability
  gating).
- `agent-images`: concise image build/pull presentation, failure log replay,
  and the `--verbose`/`SKYBOX_VERBOSE` verbosity switch.

## Impact

- **Code:** `vm/src/{ui,cli,main,up,down,ssh}.rs`,
  `crates/skybox-cli/src/{main,images}.rs` plus a new
  `crates/skybox-cli/src/progress.rs`; tests in those modules and
  `crates/skybox-cli/tests/container_sessions.rs`.
- **Out of scope:** changing VM stage order/semantics, container mounts or
  bridge behavior, image selection/build arguments, packaging/install hooks,
  `skybox vm list` output format, product version and `pkgrel`, and adding new
  third-party dependencies (progress rendering is hand-rolled with `std`).
