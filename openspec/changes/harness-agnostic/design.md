# Design

## Context

See `proposal.md` for motivation. Today the only harness-specific state is in
`crates/skybox-cli`: OpenCode paths/layout in `agent.rs`, placeholder
directories and `opencode_command()` in `main.rs`, hardcoded mount targets and
`opencode` argv in `podman.rs`, image/config schemas, and tests/docs. The
container boundary, `Record` allowlist, bridge socket exposure, image
preparation, session paths, and `skybox-mcp` stdio protocol are already
harness-neutral.

This change builds on the landed `containerized-skybox` and
`runtime-skybox-mcp-mount` changes (their code is in `main`). `skybox-mcp` stays the single
credential-free MCP shim mounted read-only at `/usr/local/bin/skybox-mcp`.
Pi documentation confirms its config directory defaults to `~/.pi/agent`,
MCP servers are configured in `<agent-dir>/mcp.json` under `mcpServers`
(`command`/`args` for stdio), global instructions live at
`<agent-dir>/AGENTS.md`, credentials at `<agent-dir>/auth.json`, and session
storage can be redirected with `PI_CODING_AGENT_SESSION_DIR` or `--session-dir`.

## Goals / Non-Goals

**Goals:**

- Make harness selection, shared configuration, mounts, and CLI execution
  data-driven from a small built-in descriptor registry.
- Keep OpenCode the default and fully backward-compatible.
- Prove the abstraction with a working built-in `pi` harness and `pi` image.
- Keep all mount/allowlist/security invariants in one generated mount list.

**Non-Goals:**

- User-defined harness descriptors in `config.json` or dynamic plugins.
- Per-project harness mapping, multiple harnesses per session, or replacing
  the bridge/MCP/egress split.
- Changing the container boundary flags, state/record layout, or VM code.

## Decisions

### 1. Built-in harness registry in `skybox-cli`

Represent harnesses as a static registry of descriptors (for example
`opencode` and `pi`) with one descriptor owning:

- harness name and explicit CLI subcommand name (same string);
- launch binary/argv for chat and one-off commands;
- shared agent layer bootstrap layout, host source paths, container target
  paths, mount modes, and session-home placeholder paths;
- harness-specific environment variables computed from the session home;
- `AGENTS.md` source and read-only target path;
- MCP bootstrap content for that harness.

`main.rs`, `agent.rs`, and `podman.rs` look up the effective descriptor instead
of branching on OpenCode. Adding a third built-in harness should require a new
descriptor plus image/docs/tests, not scattered `match` arms.

**Alternatives considered:** a trait-object plugin registry (more ceremony for
two statically known harnesses); separate CLI crates/binaries per harness
(duplicates session/container/bridge logic). **Reopen if** harnesses need
independent release cycles or a third-party extension mechanism.

### 2. Selection, config, and record schema

- Config gains top-level `default_harness` (string, default `"opencode"`),
  validated against built-in harness names alongside all other config before
  any image/state work.
- CLI gains `--harness <name>` / `--harness=<name>`, validated and stored as
  a sticky `harness_override` in the host-only `record.json` (mirroring
  `image_override`). Effective harness = record override > configured default
  > `opencode`.
- `record.json` adds optional `harness_override` (`null` or string) while
  keeping record version 1; missing/null means no override. Existing records
  and older skybox readers that ignore unknown fields continue to work with
  OpenCode as default.
- `skybox list` includes the effective harness in its session table.
- `--harness` sticky behavior matches `--image`; changing the config default
  does not clear an existing per-session override (edit the host-only record or
  delete/recreate the session, as with `image_override`).

**Alternatives considered:** inferring harness from the image name or probing
the image binary (hidden coupling and expensive/side-effectful image probing);
bumping and migrating record version immediately (unnecessary for one optional
field). **Reopen if** record schema grows multiple harness-related fields or
users need a first-class override-clear command.

### 3. Shared agent layers per harness

Keep OpenCode's existing host paths unchanged to avoid migrating existing
users: `agent/config/opencode/` → `<home>/.config/opencode`, `agent/opencode/auth.json`
→ `<home>/.local/share/opencode/auth.json`, and
`agent/config/opencode/AGENTS.md` → `<home>/.config/opencode/AGENTS.md` (`ro`).

Add pi's shared layout: host `$XDG_DATA_HOME/skybox/agent/pi/` mounted `rw` at
`<session-home>/.pi/agent`, with `agent/pi/AGENTS.md` mounted `ro` over
`<session-home>/.pi/agent/AGENTS.md`. Bootstrap existing-file-safe defaults:
`mcp.json` = `{"mcpServers":{"skybox":{"command":"/usr/local/bin/skybox-mcp"}}}`,
`auth.json` = `{}`, and a placeholder `AGENTS.md`. Preserve existing files and
reject symlinks/foreign ownership as today. Pi's default MCP exposure
(`codemode`) is accepted; users can edit the shared writable `mcp.json`.

Keep pi histories/sessions per-session by setting
`PI_CODING_AGENT_SESSION_DIR=<session-home>/.local/share/pi/sessions` in the
container environment (and creating the mount target/placeholder in session
home and image `/home/agent` for standalone one-off containers). Pi's
shared agent directory may also hold settings, models, extensions, and logs;
that is the same accepted agent-writable shared-config surface as OpenCode's
shared config directory.

**Alternatives considered:** mounting host `~/.pi`/`~/.config/opencode`
(exposes host home; rejected); sharing the whole pi agent dir including
histories between sessions (leaks histories; rejected); mounting only
individual pi files (limits `pi install`/extension persistence; rejected);
changing OpenCode paths to a new unified `<harness>/` scheme (migration churn
for no behavior gain; rejected). **Reopen if** pi gains a config layout that
cannot isolate sessions by environment, or shared logs/files become
privacy-sensitive.

### 4. Harness-derived mounts, env, fingerprint, and commands

Replace the fixed `SharedLayer` fields with descriptor-derived mount entries
and environment pairs in `ContainerSpec`. The single `run_args` generator
still emits project, session, shared harness mounts, the single read-only
`skybox-mcp` file mount, and the read-only `/run/skybox` runtime socket; tests
assert the forbidden-mount surface for each harness. The fingerprint hashes
the harness name, all mounts/modes/sources/targets, harness env, project,
session dirs, image refs, shim binary, runtime dir, and exports descriptor so
any harness change forces `ensure_container` to recreate the container while
keeping session state. Add label `skybox.harness=<name>` for observability.

Chat launch stays `podman exec -it <container> <harness-binary>` as a child
while `skybox` keeps host cwd and process-group leadership. One-off and
`exec` paths take the descriptor's command builder. Plain `skybox` continues
rejecting implicit flags with a hint naming `skybox agent <harness>`.
Explicit dispatch uses one generic command, `skybox agent <harness> <args>`,
so new built-in harnesses do not grow the skybox subcommand namespace;
`skybox opencode <args>` remains a compatibility alias for
`skybox agent opencode <args>`. Reusing a running session container requires
the `skybox.harness` label (and fingerprint/session/image checks) to match the
requested harness; otherwise the explicit CLI runs a one-off container with
the requested harness's mounts and leaves the session record/container
untouched.

**Missing harness binary:** chat launch, explicit running-container exec, and
one-off container commands run the podman child and map exit status 126/127
(Podman/runtime "executable not found") to a diagnostic naming the harness
binary and suggesting its built-in image (`default` for opencode, `pi` for pi).
There is no host-binary fallback. Other exit codes propagate unchanged.

**Alternatives considered:** a container entrypoint that runs the harness
directly (breaks the persistent sleep/reuse model and second-terminal attach);
passing harness paths as ad-hoc `--env` args outside `ContainerSpec`
(fingerprint misses changes; rejected); a separate `skybox <harness>`
subcommand per harness (grows skybox's command namespace with every harness;
rejected in favor of `skybox agent <harness>`). **Reopen if** harnesses need a
different runtime topology than `exec` on a persistent container.

### 5. Built-in images and harness/image independence

Keep built-in `default` as the Arch + OpenCode image. Add built-in `pi` image
definition at `/usr/share/skybox/images/pi/Containerfile` installed by
packaging: Arch base, Node.js/npm, pinned
`@mariozechner/pi-coding-agent@0.73.1` installed globally (binary `pi`),
non-root agent user, and mount-target placeholders `/home/agent/.pi/agent`,
`/home/agent/.pi/agent/AGENTS.md`, and
`/home/agent/.local/share/pi/sessions`; no baked credentials and no
`skybox-mcp`. `BUILTIN_IMAGES`/validation reserves both `default` and `pi`;
`default_image`/project prefixes/`--image` keep existing precedence.
Packaging names the pi source `Containerfile.pi` via a packaging-level symlink
because makepkg flattens local `source=()` entries to their basenames in
`$srcdir`, which would otherwise collide with the default `Containerfile`;
`sha256sums` lists both sources and `package()` installs both definitions.

Harness and image stay orthogonal: selecting `--harness pi` does not silently
change the image. If the selected image does not contain the harness binary,
container launch/exec fails with a diagnostic naming the harness binary (and
suggesting an image that provides it) rather than falling back to a host
binary. Docs show the paired selection (`default_harness`/`default_image` or
project image prefix) for a pi-default setup.

**Alternatives considered:** putting both harnesses in `default` image
(bloats base image and Node dependency for OpenCode users); implicit
harness→image mapping (conflicts with explicit image/project selection and
surprises users); no built-in pi image (weaker end-to-end test case). **Reopen
if** pi is available as a lightweight Arch package or users want paired
default image selection in config.

## Risks / Trade-offs

- **Pi npm/image churn** → pin the pi package version in the Containerfile and
  rely on version-tagged image rebuilds; tests check the image definition and
  planning, fake-Podman integration tests do not build real images.
- **Harness/image mismatch** → clear missing-binary diagnostic and docs;
  keep selection orthogonal.
- **Shared pi directory holds extensions/logs** → same accepted writable
  shared-layer tradeoff as OpenCode config; sessions/histories remain
  per-session; never mount host `~/.pi`.
- **One-time container recreation after fingerprint change** → containers are
  disposable and session state is preserved; document in upgrade notes.
- **Downgrade/older record reader** → extra `harness_override` field is
  ignored by older skybox, falling back to OpenCode; no record corruption.
- **Output/test churn from `skybox list` harness column** → update integration
  and snapshot-like assertions together.

## Migration Plan

1. Land descriptor/registry, config/record fields, shared-layer and mount
   generalization with OpenCode behavior unchanged; run workspace and
   fake-Podman tests.
2. Add pi descriptor, pi shared bootstrap, explicit `skybox agent pi`, and built-in
   pi image definition; update packaging and tests.
3. Update README, AGENTS invariants, openspec config context; bump product
   version 2.1.0 → 2.2.0 via `mise run release --pkgver 2.2.0` and refresh
   packaging sums.
4. Existing sessions need no migration (missing record override = OpenCode);
   first use of pi initializes `$XDG_DATA_HOME/skybox/agent/pi/`. Rollback to
   the previous package keeps session state and ignores the extra record
   field, returning to OpenCode behavior.
