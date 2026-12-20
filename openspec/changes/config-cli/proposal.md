# Proposal

## Why

Selecting an image currently requires editing `$XDG_CONFIG_HOME/skybox/config.json`
by hand or passing a sticky per-session `--image` override. Users need a safe
CLI way to choose an image either for the current project or as the global
default, without hand-editing JSON or remembering which raw config key applies.
More configuration settings will need the same project-versus-global decision,
so a one-off image-only command would have to be duplicated or replaced later.

## What Changes

- Add a generic `skybox config` command surface with `get`, `set`, and `unset`
  over logical settings rather than raw JSON keys. Initially the only logical
  setting is `image`.
- Model setting scope explicitly: `image` maps to the current canonical
  project's entry under `projects` for project scope, and to `default_image`
  for global scope (`--global`). Settings that support only one scope enforce
  that scope; unsupported scope requests are refused with an actionable error.
- Make config writes validate the resulting document with the same rules as
  session launch before replacing the config file, preserving unrelated
  settings and refusing invalid/unknown image selections without changing
  state.
- Keep config commands config-only: they do not start, stop, or recreate
  containers, and an existing session's `--image` override continues to take
  precedence over project and global configuration.
- **Supersedes/narrows:** none of the sandbox boundary decisions. This
  complements the `agent-images` selection precedence (session override >
  longest project prefix > global default) without changing it. Out of scope:
  managing image definitions under `images`, editing or clearing session
  overrides, raw arbitrary JSON key editing, and settings for features not yet
  implemented (such as harness selection).

## Capabilities

### New Capabilities

- `configuration`: logical configuration settings, scope-aware
  project/global mapping, validation, and safe config-file updates through the
  `skybox config` CLI.

### Modified Capabilities

- None; existing `agent-images` selection precedence and session behavior are
  unchanged.

## Impact

- **Code:** `crates/skybox-cli` (CLI command dispatch, config parsing/writing
  and validation, project canonicalization, tests).
- **Docs:** `README.md` configuration section and `skybox --help`; update the
  change's design/tasks. PRs do not bump the product version; releases are cut
  after merge with `mise run release` (conventional commits pick the version).
- **No** changes to the sandbox boundary, mounts, bridge/MCP, egress crates,
  session state schema, or packaging beyond the normal version bump.
