# Design

## Context

`vm/src/ui.rs` ran a flat stage table and printed `[n/N] stage` on stdout and
`ok (x.xxs)` as a detail line. `vm/src/ssh.rs` ran ssh with inherited stdio so
boot probes leaked `kex_exchange_identification` stderr every two seconds, and
the cloud-init wait hid its output behind a shell redirection with `|| true`.
`crates/skybox-cli/src/images.rs` ran `podman build`/`pull` with inherited stdio
and printed headings to stderr, so a cached build emitted many lines per image.
The two Rust projects are independent (`vm/` is a standalone workspace excluded
from the root workspace and has no shared library crate with `skybox-cli`), and
the CLI must stay free of an HTTP/TLS stack (D14).

## Goals / Non-Goals

**Goals:**

- One overwritten live line per running phase/stage with spinner, current
  stage, and elapsed time; one result line per completed phase/stage (green `✔`
  or red `✖` plus elapsed).
- Collapse `skybox vm up` into four phases (`prepare`, `boot`, `ssh`, `access`)
  and `down` into `prepare`, `stop`, `access`, `cleanup`, while `--verbose`/`-v`
  restores every `[n/N] name` stage line and detail output.
- Suppress SSH probe stderr during the wait loop; show retry attempts on the
  live spinner line; print the last probe stderr lines only on boot timeout;
  report cloud-init completion/failure clearly.
- Capture Podman build/pull output in the quiet default, print one concise
  colored result line per step, replay full captured output before the existing
  error on failure, and offer `--verbose`/`-v` and `SKYBOX_VERBOSE` to stream
  the full output.
- Respect non-TTY, non-empty `NO_COLOR`, and `TERM=dumb` with plain output (no
  ANSI, no spinner animation, no carriage returns) in both tools.
- Keep exit codes, existing error/hint wording where reasonable, flag rejection
  rules, and all existing tests intact.

**Non-Goals:**

- New crates or dependencies, a shared UI library crate between `vm/` and
  `skybox-cli`, or asynchronous tasks/runtime.
- Changing stage order or core lifecycle behavior, container/VM mounts, bridge
  authority, or `skybox vm list` formatting.
- Changing packaging, version, or `pkgrel`.

## Decisions

### 1. Hand-rolled ANSI/spinner helpers in each project (no new crates)

Both `vm/` and `skybox-cli` implement small `Style`/`render_result_line`/
`render_live_line`/elapsed helpers with `std` only, plus a background spinner
thread started only when stdout/stderr is a terminal and color is not disabled.
Rendering is factored into pure functions so color gating, plain fallback,
failure lines, and elapsed formatting have unit tests without a TTY.

Alternatives rejected: adding `indicatif`/`console`/`anstream` (adds dependencies
and lockfile churn, unnecessary for ~200 lines, and `vm/` has a committed
standalone lockfile); a shared crate (cross-workspace coupling between a host
standalone VM crate and the CLI whose dependency boundary is explicitly
separate). Reopen if output grows into a richer interactive UI.

### 2. Global process UI config with buffered details

`vm/src/ui.rs` keeps the process-wide verbose/dry-run/capability configuration
behind a `Renderer` (`vm/src/ui/renderer.rs`) that tracks the active spinner line
behind a mutex. stdout has full `Caps` (color + live spinner); stderr is modeled
as a styling-only `StyleCaps` (color only), so stderr color and clear sequences
are gated by stderr's own capability and never leak into a redirected file; the
spinner always lives on stdout.
`say!`/`detail!`/`warn!`/`error!` route through it; emitting a line while a
spinner is actually active clears and re-renders the active line under the same
lock, and ordinary output when no spinner is active gets no clear sequences.
When writing a stderr line around an active stdout spinner, the clear sequence
is written and flushed to stdout before the stderr line, and stderr is flushed
before the stdout spinner redraw, so line-buffered stdout preserves the observed
`clear -> stderr line -> redraw` order.
`detail!` prints immediately in verbose or dry-run mode and otherwise buffers
per stage; the buffer is discarded on success and flushed to stderr on failure
(`--verbose` or failure only). `set_stage_note` lets the SSH wait update an
attempt/cloud-init note on the live line without printing extra lines.

Alternatives rejected: passing a UI context through every stage signature (large
mechanical churn and dry-run helpers in `access.rs`/`exec.rs` would all need
plumbing); printing retry attempts as separate lines (defeats reduced clutter and
breaks non-TTY logs); writing live lines to stderr (keeps stdout consistent with
existing VM output and keeps the spinner line's carriage returns off piped
stderr).

### 3. Four-phase presentation with verbose stage lines

`Stage` carries a `Phase` plus name/function; `run_stages` groups consecutive
stages by phase in default mode and runs a per-stage single-line progress in
verbose mode. The default live line shows the phase and the current sub-stage
(e.g. `prepare · base image`), the completion line shows `✔ prepare <elapsed>`,
and a failure shows `✖ prepare (failed at base image) <elapsed>` so the exact
stage is never lost. `down` maps `preflight` to `prepare`, `domain` to `stop`,
`agent access` to `access`, and `files`+`last-run marker` to `cleanup`.

Alternatives rejected: hiding sub-stages entirely from the live line (loses
useful progress during a long `base image` download); keeping the old 2-line
stage output in verbose (contradicts single-line results); inventing a separate
phase table (one stage table remains the source of order and grouping).

### 4. Captured Podman output with replay-on-failure and explicit verbosity

`skybox-cli/src/progress.rs` exposes a `Reporter` used by `prepare_image`.
Verbosity only selects whether Podman output is captured
(`Command::output()`) or streamed live (inherited stdio). Both modes render the
same concise result line per step: green `✔` with the label, tag/reference, and
elapsed time on success, or red `✖` with the failure label and elapsed time on
failure (a spinner overwrites the live line in interactive default mode). The
success/failure outcomes share one diagnostic and exit-code path: a failure
prints the concise `✖` line first, then—default mode only—replays the full
captured stdout/stderr, then prints the existing `skybox: image build failed for
...` (or pull) line and returns its exit code. Verbose mode (`--verbose`/`-v`
root flag or truthy `SKYBOX_VERBOSE`) streams Podman output live and still
renders the concise result line, including on failure, without captured replay.
The root flag parser keeps consuming only leading skybox flags; a `--verbose`
after a positional/OpenCode flag is still rejected with the existing `skybox
opencode` hint.

Alternatives rejected: always streaming Podman output and filtering lines with a
regex (fragile across Podman versions/progress formats, still loses ordering on
failure); writing captured logs to a temp file (unneeded; `Command::output`
captures finite build output in memory); `--quiet` instead of `--verbose`
(default must be concise per the request, so an opt-in verbose switch is
backwards-compatible); forwarding `--verbose` to OpenCode (must not forward
flags); only `SKYBOX_VERBOSE` (a root flag is discoverable in `skybox --help`,
and the env covers `skybox opencode ...`, which cannot take root flags).

### 5. Cloud-init and SSH probe diagnostics

`vm/src/ssh.rs` gains `vm_ssh_output` capturing stdout/stderr with stdin null;
`vm_ssh` and probes use it. `wait_for_ssh` keeps the last non-empty stderr tail
per attempt (an empty later probe does not erase earlier useful lines) and
reports at most five lines only when the deadline is reached, before the
existing `ssh did not answer` warning, `diagnose_boot` output, and `boot failed;
inspect ... --keep` error hint. The cloud-init wait runs `timeout 240 cloud-init
status --wait` as argv without shell redirection so the exit status is
meaningful; success prints `skybox vm: cloud-init finished` in the default view
as well as verbose mode, and failure warns with the last status line while still
succeeding because the guest is usable.

Alternatives rejected: silencing ssh completely (loses the only diagnostic for
why a guest never answers); printing every failed probe (the noise complained
about); keeping `>/dev/null 2>&1 || true` (made cloud-init failures invisible).

### 6. Summary and dry-run wording

`up` prints a single concise banner line (`starting run <id>`) instead of
run/domain/alias, and ends with a compact colored block: `✔ ready: <domain>`
(green) or the existing yellow `dry-run complete: nothing was changed`, followed
by run, domain, alias, ssh, latest alias, rsync copy, stop, and list commands.
`down` prints one concise `stopping <id> (alias <alias>)` line. Error output in
`main` is a single red line through `ui::error` preserving the existing
`skybox vm: error: ...` text and hints.

Alternatives rejected: no banner at all (keeps the run id out of sight during a
long boot); printing a green ready line on dry-run (misleading because nothing
was created).

## Risks / Trade-offs

- [Spinner thread writes to stdout/stderr from another thread] → All active-line
  writes and line emission serialize on the active-line mutex while holding the
  stream writers; the thread is only started for live TTY stdout and is joined
  before the final result line. stdout and stderr capability flags are detected
  independently so redirected stderr never receives escapes or clear sequences.
  If output is redirected mid-run this is still bounded to the configured mode.
- [Buffered detail loss on success] → Intentional for reduced clutter; details
  remain available with `--verbose` and are flushed on failure. Dry-run always
  shows details so commands/XML stay visible.
- [Captured Podman output memory] → Podman build/pull logs are line-oriented
  progress text; capturing them for replay is small and bounded by one build.
- [Unicode `✔`/`✖`/spinner glyphs] → Plain mode keeps `✔`/`✖` (no ANSI); if a
  terminal/codepage cannot render them, output remains readable ASCII labels.
  Reopen if a portable ASCII-only mode is requested.
