# Design

## Context

See `proposal.md` for why. Today `crates/skybox-cli/src/config.rs` parses and
validates `$XDG_CONFIG_HOME/skybox/config.json` into a `Config` with
`default_image`, `projects`, and `images`. Session launch resolves images with
`--image` override > longest project-path prefix > `default_image`. There is
no CLI that writes this file, and the parser rejects unknown fields, malformed
paths, and unknown image references before any session state changes.

The command must fit the existing CLI dispatch in `main.rs`, reuse
`Paths::from_env`, `canonical_project`, `validate_project_path`, and the
config validation rules, and remain independent of Podman/session preflight and
the bridge/egress crates.

## Goals / Non-Goals

**Goals:**

- One extensible command surface for logical configuration settings, with
  per-setting scope support and storage mapping decoupled from the CLI.
- `image` works for both project scope and global scope, with safe validated
  updates and predictable `get`/`set`/`unset` semantics.
- No runtime side effects: config commands only read/write `config.json`.

**Non-Goals:**

- Managing image definitions (`images`), writing Containerfiles, or pulling
  images.
- Clearing or editing session records and their `image_override` values.
- Managing `default_harness` or other settings from future changes until those
  settings exist in the config schema.
- A generic JSON/JSONPath editor exposing arbitrary fields.

## Decisions

### 1. Logical settings with a scope table

Define a small setting registry in `skybox-cli` where each setting declares
its supported scopes and per-scope read/write/remove mapping. Initially:

| Setting | Project scope | Global scope |
|---|---|---|
| `image` | `projects[<canonical project>]` | `default_image` |

CLI shape: `skybox config get|set|unset [--global] <setting> [<value>]`.
`--global` is accepted before or after the verb; unknown flags are refused.
Resolution rules:

- A setting supporting both scopes targets project scope by default and global
  scope with `--global`.
- A setting supporting only one scope uses that scope; passing the flag for an
  unsupported scope is refused with a diagnostic naming the setting's allowed
  scopes.
- Project scope requires the current directory to canonicalize to a valid,
  non-protected project path (reusing `canonical_project` and
  `validate_project_path`); missing/invalid project context is refused.
- Unknown settings, missing arguments, and extra arguments exit non-zero
  without touching the file.

`get` for `image` reports the effective selection at that scope: project scope
uses the existing longest-prefix selection (falling back to `default_image`),
and global scope reports `default_image` (or built-in `default`). `set` writes
the exact canonical project entry or `default_image`. `unset` deletes only the
exact project entry (revealing any ancestor rule or global default) or removes
`default_image` (restoring the built-in default); unsetting an entry that is
not explicitly configured is refused. This asymmetry is deliberate: `get`
answers "what image applies here?", while mutations stay explicit and do not
silently rewrite inherited prefix rules.

Alternatives considered:

- **An image-specific `skybox image ...` command.** Simple for the immediate
  need, but it would be duplicated for the next setting needing project/global
  choice (for example harness selection). Rejected.
- **Raw key paths (`skybox config set default_image ...`,
  `projects.<path>`).** Exposes storage details, makes arbitrary project paths
  awkward as keys, and splits one logical setting across two commands. Rejected.
- **A blanket `--global` over arbitrary JSON fields.** The flag would target
  different schemas and allow bypassing validation; rejected by the setting
  registry.

Reopen if a future setting cannot be expressed as a single logical setting
with a scope mapping; then extend the registry or introduce a dedicated
subcommand for that domain.

### 2. Read-modify-validate-write using raw JSON plus typed validation

Load the existing file (missing file means `{}`), parse JSON, and mutate only
the targeted key in the raw JSON value so unrelated entries are retained
verbatim in value. Then serialize the candidate and run the existing
`Config::parse` validation on it, including image-name resolution against
`images`/built-ins and filesystem checks for Containerfile entries. Only after
validation succeeds is the file replaced. Errors on any step (invalid existing
config, invalid JSON, unknown image, invalid path, syntax errors) leave the
file untouched.

For the `image` setting, `set` validates the new name through the candidate
config rather than duplicating name rules; `default` remains valid as the
built-in image. Image definitions are not modified by these commands.

Alternatives considered:

- **Serialize the typed `Config` back to JSON.** Requires adding serialization
  and risks reordering or losing distinction between omitted defaults and
  explicit values; using the existing JSON value with typed validation keeps
  the edit local. Rejected.
- **Skip validation and write JSON directly.** Could produce a config that
  breaks the next launch and violates the "refuse before changing state" rule.
  Rejected.

### 3. Atomic replacement and failure behavior

Create missing parent directories for the config file. Write the validated
candidate to a temporary file in the same directory, flush/sync it, and rename
it over the config path so readers see either the old or new document. If the
config path already exists and resolves to a regular file (including through a
symlink), replace the resolved target; refuse non-regular paths. Keep the
read-modify-write human-oriented; concurrent writers are last-writer-wins
(acceptable for this CLI, revisit with a lock if automation starts writing
config).

Config commands do not run Podman preflight, create directories for sessions,
touch `record.json`, or start/stop/recreate containers. Existing session
`image_override` remains the highest precedence; for the `image` setting the
command may print an informational stderr note when the current project has a
session override, without clearing it.

## Risks / Trade-offs

- **Existing invalid config blocks automated fixes.** If a user has a broken
  JSON file, config set/unset refuses instead of overwriting it; they must fix
  it manually. This is safer than clobbering unrelated settings.
- **Symlinked config files.** Atomic rename can replace a link rather than its
  target; resolve the existing regular file target before writing, and document
  the refusal for non-regular config paths.
- **Concurrent writers can lose updates.** Last-writer-wins is acceptable for a
  human CLI; a lock can be added later without changing the CLI contract.
- **Stale expectations around session overrides.** Users may expect changing
  project/global defaults to switch an already-overridden session; the spec
  keeps precedence intact and the optional stderr note makes that visible.

## Migration Plan

No data migration is required. Existing config files remain valid; the command
reads and preserves them. PRs do not bump the product version; the next SemVer
version is derived from conventional commits by `mise run release` after merge.
