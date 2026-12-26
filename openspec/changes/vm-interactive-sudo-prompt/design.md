# Design

## Context

The VM progress UI runs a background spinner thread that periodically writes
`\r\x1b[2K<live line>` to stdout whenever stdout is a live terminal. During
`skybox vm up`/`down` preflight the stage is active when `exec::warm_sudo` runs
`sudo -v` with inherited stdio so the password prompt can use the terminal.
Both write to the same terminal: the spinner erases the sudo prompt and any
input feedback. The renderer already serializes all active-line writes on a
mutex, so the fix belongs there rather than in sudo invocation semantics.

## Goals / Non-Goals

**Goals:**

- Leave the terminal clean for the interactive `sudo -v` prompt and keep the
  spinner from writing or redrawing until sudo exits.
- Resume the live phase/stage line afterward, with the elapsed time and current
  sub-stage/note state intact.
- Make suspension nesting-safe and a no-op in plain/non-live output modes.
- Cover the behavior with deterministic renderer unit tests without needing a
  TTY or exercising real sudo.

**Non-Goals:**

- Changing how or when sudo is invoked, privilege scope, or captured command
  stdio.
- Suppressing spinner updates around non-interactive commands or downloads.
- Adding dependencies, changing stage order, or altering plain-mode output.

## Decisions

### 1. Suspension counter in the renderer state

`Renderer`'s active-line mutex becomes `State { active, suspended: u32 }`.
`suspend` increments the counter and clears (`\r\x1b[2K`) only on the first
suspension while an active line exists. `resume` decrements and redraws the
active line only when the counter reaches zero. While suspended, tick/note/sub
updates still update the stored `Active` fields but write nothing, and normal
line emitters treat the line as inactive so output prints plainly. `finish`
takes the active state as before and clear-prefixes only when it was visible.

**Alternatives considered:** stopping the spinner thread for the prompt and
restarting it (requires moving thread ownership out of `run_stage`/`run_phase`
or reworking the stage API); building the whole line only after sudo (loses
progress and is more invasive); writing the spinner to stderr instead (still
shares the terminal with sudo's `/dev/tty` prompt).

### 2. RAII `ui::suspend_live()` guard used by `warm_sudo`

`ui` exposes a `LiveSuspend` guard that calls renderer `suspend` on creation and
`resume` on drop, holding stdout's lock for each operation. `exec::warm_sudo`
creates the guard before `sudo -v` and keeps it alive across `status()`, so
early errors and normal exit both restore the renderer. The guard is the
single point any future interactive child would use.

**Alternatives considered:** piping the password with `sudo -S` or an askpass
helper (changes authentication UX/security and breaks existing sudo setups);
detecting sudo prompt text on `/dev/tty` (races with terminal I/O and requires
tty reading); suspending around every inherited command in `exec::run` (would
hide the spinner during long downloads/build-like commands that never read the
terminal).

### 3. Scope to warm_sudo

`warm_sudo` is the only deliberate interactive terminal handoff in the VM
lifecycle: every later privileged call relies on the warmed sudo timestamp and
uses captured/piped stdio. Keeping the guard local to `warm_sudo` fixes both
collapsed phases and `--verbose` stages for `up` and `down` without changing
other output behavior.

**Reopen if:** another VM command intentionally attaches an interactive child
to the terminal (for example an editor or password prompt); that command must
wrap itself in `ui::suspend_live()` as well.

## Risks / Trade-offs

- **Output during suspension prints plainly** instead of clearing/redrawing a
  live line. That is intended while the prompt owns the terminal, and the
  renderer resumes normally when the guard drops.
- **Elapsed time includes prompt time** because the stage clock keeps running;
  the line reflects total stage duration rather than excluding sudo waiting.
