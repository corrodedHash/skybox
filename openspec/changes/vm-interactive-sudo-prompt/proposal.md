# Proposal

## Why

`skybox vm up` and `skybox vm down` warm the sudo timestamp during preflight
while the live phase/stage spinner is running. The spinner thread keeps
redrawing a `\r\x1b[2K` line on stdout while `sudo -v` prompts on the terminal,
so the password prompt and typed input are erased and hidden; the command can
appear stuck or fail with `sudo: a password is required`.

## What Changes

- Pause the live progress line before an interactive sudo prompt: clear the
  active line once, suppress all spinner updates and redraws while the child
  runs, and resume the line after it exits.
- Expose this as a nested-safe RAII suspension in the VM progress renderer and
  use it around `warm_sudo`'s `sudo -v` call, covering both `up` and `down`
  (default and `--verbose` views).
- Keep plain/non-live output unchanged: no clear or resume sequences are
  emitted when stdout is non-terminal, `NO_COLOR` is non-empty, or `TERM=dumb`.
- Add renderer unit tests for clear-once suspension, nested guards, output
  during suspension, and resume behavior; update `README.md` and
  `vm/README.md`.

## Decisions

- No existing decision is superseded or narrowed. The container boundary,
  `keep-id`, capability bridge, guest isolation, and VM lifecycle semantics are
  unchanged. This only fixes terminal ownership during the existing password
  prompt; VM stage order, sudo privilege scope, and packaging/version metadata
  are unchanged.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `skybox`: VM lifecycle progress pauses and clears its live line while an
  interactive sudo password prompt owns the terminal, then resumes.

## Impact

- **Code:** `vm/src/ui/renderer.rs`, `vm/src/ui.rs`, `vm/src/exec.rs`.
- **Out of scope:** changing sudo invocation, non-interactive/captured commands,
  VM defaults or lifecycle, container mounts/bridge, packaging, dependencies,
  product version, and `pkgrel`.
