# Design

## Context

See `proposal.md`. `crates/skybox-cli/src/agent.rs` initializes the shared
per-user agent layer at `$XDG_DATA_HOME/skybox/agent/` with
`config/opencode/{opencode.json,AGENTS.md}` and `opencode/auth.json`.
`crates/skybox-cli/src/podman.rs` currently emits three shared mounts:

- shared `config/opencode/` → `<home>/.config/opencode` (`rw`),
- shared `opencode/auth.json` → `<home>/.local/share/opencode/auth.json` (`rw`),
- shared `config/opencode/AGENTS.md` → `<home>/.config/opencode/AGENTS.md` (`ro`).

`main.rs` also creates an empty `AGENTS.md` placeholder in the session home
solely for the separate file mount. The archived `containerized-skybox` design
documented the shared config directory as an intentionally agent-writable
surface; that decision is narrowed here.

## Goals / Non-Goals

**Goals:**

- Make the shared OpenCode config directory read-only in every persistent and
  one-off container, covering global `AGENTS.md` and all shared agent/command/
  skill/config files as one host-owned directory mount.
- Keep shared provider auth writable so login persists across sessions.
- Keep mount generation centralized in `run_args` and keep the container
  fingerprint sensitive to the mount change so existing containers are
  recreated once.
- Keep the launcher bootstrap/non-overwrite/symlink-rejection behavior intact.

**Non-Goals:**

- Mounting host `~/.config/opencode` or any new host path.
- Making provider auth read-only or changing login mechanics.
- Adding per-session overlays for config changes or writable copies.
- Changing image definitions, packaging, or `skybox-mcp`/bridge behavior.

## Decisions

### 1. One read-only directory mount for shared config

Replace the `rw` directory mount with a `ro` directory mount at
`<session-home>/.config/opencode`, and delete the separate `AGENTS.md`
read-only file mount and its `SharedLayer::agents_md` field. The directory
mount already exposes the global `AGENTS.md` at
`<session-home>/.config/opencode/AGENTS.md`; keeping a nested single-file
mount is redundant and makes the mount list and fingerprint carry an extra
path for no enforcement benefit.

The session-home `AGENTS.md` placeholder is removed because the shared config
directory mount provides the target file. Existing session homes keep any
placeholder file already on disk; it is hidden behind the directory mount.

**Alternatives considered:** keeping the config directory writable and only
keeping `AGENTS.md` read-only (the status quo: agents can still edit shared
config/agent definitions, which the user explicitly wants stopped); mounting
config read-only only in persistent session containers but writable in one-off
`skybox opencode` containers (inconsistent across commands and risks a
different config surface depending on container reuse); mounting individual
config files read-only (misses new agent/command/skill files and makes adding
files a launcher change). **Reopen if** OpenCode adds a required runtime write
inside the config directory that cannot be redirected to per-session state; the
first response would be to isolate that file rather than widening the whole
directory.

### 2. Keep provider authentication writable

`opencode/auth.json` remains mounted `rw` at
`<session-home>/.local/share/opencode/auth.json`. `skybox opencode auth login`
runs inside a one-off container and must persist the credential in the shared
layer for every session; auth is not the global-instruction confusion source.

**Alternatives considered:** making auth read-only too (breaks provider login
unless auth moves to a writable per-session overlay, which defeats sharing
logins across sessions). **Reopen if** users want auth scoped per session or
per provider instead of shared.

### 3. Host-side config edits; read-only CLI commands remain

Users edit `opencode.json`, MCP registration, global `AGENTS.md`, and shared
agent/command/skill files on the host under
`$XDG_DATA_HOME/skybox/agent/config/opencode/`. The launcher's bootstrap still
creates missing defaults on first launch without overwriting existing files and
still rejects symlinks. Since the directory is read-only in containers,
`skybox opencode mcp add` cannot persist config changes; documentation points
to editing `opencode.json` on the host instead. Read-only commands such as
`skybox opencode mcp list` and auth login (writes only `auth.json`) keep
working.

**Alternatives considered:** special-casing `skybox opencode mcp add` to mount
config read-write (inconsistent with running sessions and turns a broad
surface writable again); adding a new host command for config edits (no need:
the shared directory is a normal user-owned host directory). **Reopen if**
users need a first-class CLI for shared config mutations that is guaranteed to
run only from the human host.

### 4. Fingerprint and recreation

Removing `agents_md` from `SharedLayer`/`spec_fingerprint` and changing the
config mount mode changes `skybox.config`; `ensure_container` removes and
recreates the container once while preserving session state. The `/var` host
state record is unchanged.

**Alternatives considered:** bumping record schema (unnecessary; no record
field changes) and leaving the old hash inputs (would not reflect the mode
change). **Reopen if** the fingerprint stops covering mount modes (it currently
covers mount paths and the generated argv is a direct function of the struct).

## Risks / Trade-offs

- **`skybox opencode mcp add` fails to write shared config** → Documented
  breaking change; edit `$XDG_DATA_HOME/skybox/agent/config/opencode/opencode.json`
  on the host. The default config already registers `skybox`, so normal use is
  unaffected.
- **An OpenCode feature writes inside the config directory** → The config
  directory is read-only, so such a write fails or is skipped; observed
  read-only config use (`opencode --version`, `--help`, `mcp list`, `run`)
  works with a read-only config directory, and runtime state/history/logs live
  under per-session `~/.local/share/opencode` and `~/.local/state/opencode`.
  Reopen decision 1 if a required config write emerges.
- **Older container still running with writable config** → Its `skybox.config`
  label differs from the new fingerprint, so the next launch recreates it with
  the read-only mount; no manual action needed.
