# Spec Delta

## ADDED Requirements

### Requirement: VM lifecycle phase and stage progress

The VM lifecycle commands SHALL present concise single-line progress. By default `skybox vm up` SHALL group stages into `prepare`, `boot`, `ssh`, and `access` phases, and `skybox vm down` SHALL group them into `prepare`, `stop`, `access`, and `cleanup` phases. `--verbose`/`-v` SHALL show every `[n/N] <stage>` line with timing and detailed output instead of collapsed phases.

#### Scenario: Live terminal progress overwrites one line per phase
- **WHEN** `skybox vm up` runs on an interactive terminal in the default view
- **THEN** each phase shows an animated spinner with the current phase (and running sub-stage) and elapsed time, and on completion that same line is overwritten with a single green `✔` result and elapsed time with no separate timing line; `skybox vm down` does the same with its phases.

#### Scenario: Verbose shows every stage with timing
- **WHEN** the user runs `skybox vm up --verbose` (or `-v`)
- **THEN** all 11 stages appear with `[n/11] <stage>` labels, timings, and detailed output lines, and `skybox vm down --verbose` shows its 5 `[n/5] <stage>` stages.

#### Scenario: Detail lines do not corrupt the spinner line
- **WHEN** a detail or status line is emitted while a phase spinner is active on an interactive terminal
- **THEN** the spinner line is cleared, the line is printed, and the spinner line is re-rendered below it.

#### Scenario: Failure names the exact stage and keeps details
- **WHEN** a VM stage fails in the default view
- **THEN** the red failure line names the failed phase and exact failing stage with elapsed time, buffered detail lines are printed on failure even without `--verbose`, and the existing actionable error hint is preserved.

### Requirement: VM terminal capability fallback

VM progress SHALL overwrite a single live line with a red `✖` failure result and elapsed time on failure. Color and spinner capability SHALL be detected per stream: non-terminal streams, non-empty `NO_COLOR`, and `TERM=dumb` disable ANSI color and spinner animation for that stream. Disabled output MUST use plain single-line results with no carriage returns, and lines with no active spinner MUST NOT include clear sequences.

#### Scenario: Plain fallback without ANSI or overwrites
- **WHEN** `skybox vm up`/`down` runs with a non-terminal stdout, non-empty `NO_COLOR`, or `TERM=dumb`
- **THEN** each disabled stream omits ANSI escapes, spinner frames, and carriage-return overwrites (`NO_COLOR` and `TERM=dumb` disable both streams), and completed phases or verbose stages print plain `✔`/`✖` result lines with elapsed time.

#### Scenario: Non-spinner and redirected-stderr output stays clean
- **WHEN** `skybox vm` writes an ordinary stdout line with no active spinner, or writes stderr while stderr is redirected on a terminal stdout
- **THEN** capabilities are detected per stream, the ordinary stdout line has no clear sequences, and the redirected stderr file receives plain text with no ANSI escapes or carriage-return clear sequences.

### Requirement: VM SSH wait and cloud-init diagnostics

While `skybox vm up` waits for ssh it SHALL suppress per-poll ssh stderr, MAY show retry attempts as a transient note on the live spinner line, and SHALL print only the last non-empty probe stderr tail (last few lines) when the boot timeout is reached before the existing boot diagnostics and hints. Cloud-init completion or failure SHALL be reported clearly while a usable guest remains usable.

#### Scenario: Probe noise is suppressed during boot
- **WHEN** the ssh wait loop polls a guest that is still booting
- **THEN** per-poll ssh stderr such as `kex_exchange_identification` is not printed, and retry attempts appear only as an unobtrusive transient spinner note when live output is enabled.

#### Scenario: Boot timeout prints the last non-empty probe stderr lines
- **WHEN** the boot timeout is reached without a successful ssh probe
- **THEN** the last few non-empty probe stderr lines from earlier attempts are preserved even if the final probe's stderr was empty and are printed before the existing `ssh did not answer`, `diagnose_boot` output, and `boot failed; inspect ... --keep` error hint.

#### Scenario: Cloud-init status is reported
- **WHEN** ssh becomes reachable and the guest runs cloud-init
- **THEN** `skybox vm up` waits for cloud-init status and prints `cloud-init finished` on completion, or warns with a concise reason while still succeeding if cloud-init did not finish cleanly because the guest remains usable.

### Requirement: VM summary, errors, and banner output

`skybox vm up` SHALL end with a compact colored summary listing the run id, domain, alias, ssh command, latest alias, rsync copy line, stop command, and list command, using a green ready line only when changes were made. Errors SHALL be concise red lines naming the failed phase/stage and actionable hint, with detailed logs only under `--verbose` or on failure. The multi-line top banner SHALL be replaced by at most one concise line.

#### Scenario: Ready summary card
- **WHEN** `skybox vm up` completes successfully
- **THEN** the summary block contains the run id, domain, alias, `ssh vm-<id>`, `ssh vm`, rsync copy line, stop command, and list command under a green ready line.

#### Scenario: Dry-run summary is not labeled ready
- **WHEN** `skybox vm up --dry-run` completes
- **THEN** it prints the existing `dry-run complete: nothing was changed` wording without a green ready line, while still printing the planned ssh/copy/stop/list lines and dry-run commands/XML.

#### Scenario: Concise single-line banner and errors
- **WHEN** `skybox vm up` or `down` starts or fails
- **THEN** startup prints at most one concise line containing the id, and a top-level error is one concise red line preserving the existing message and actionable hint.

## MODIFIED Requirements

### Requirement: Disposable VM lifecycle

The system SHALL provide `skybox vm up`, `skybox vm down`, and `skybox vm list` as human-run lifecycle commands for disposable libvirt guests that do not change the skybox boundary. `skybox vm up`/`down` SHALL support `--verbose`/`-v` for detailed stage output and SHALL preserve stage order and guest lifecycle semantics while presenting concise phased progress by default.

#### Scenario: Multiple independent guests
- **WHEN** the user runs `skybox vm up` more than once
- **THEN** each run gets its own ed25519 key, known_hosts entry, `Host vm-<id>` ssh alias, ssh port, and libvirt domain; `skybox vm list` reconciles runs, and concurrent lifecycle changes serialize on a lock.

#### Scenario: Human-run boundary
- **WHEN** the sandboxed agent tries to run `skybox vm up` or `skybox vm down`
- **THEN** it fails at preflight because the sandbox has no `/dev/kvm` and no sudo, while the guest has no host filesystem or host credentials.

#### Scenario: Teardown
- **WHEN** the user runs `skybox vm down <id>` or `skybox vm down --all`
- **THEN** the selected guest is powered off, undefined, and its run directory and per-run key are removed without affecting other guests.
