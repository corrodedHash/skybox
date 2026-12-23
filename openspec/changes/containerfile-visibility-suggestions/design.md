# Design

## Context

See `proposal.md` for motivation. Today `skybox-cli` already passes a trusted
launcher descriptor to containers through an environment variable
(`SKYBOX_EXPORTS`) and exposes it to agents as a read-only MCP resource
(`skybox://exports`); `skybox-mcp` is a credential-free stdio shim that routes
fixed capability tools to the optional session bridge. Image planning in
`images.rs` already produces a typed `ImagePlan` with the top-level
Containerfile/context and an optional `BaseProfilePlan`, and
`prepare_image` currently discards that plan after building. Session data is
mounted path-identically, so a file written by an agent into session data is
visible to the host under `$XDG_DATA_HOME/skybox/sessions/<session-id>/`.
The in-flight `harness-agnostic` change keeps the MCP server common to all
harnesses, so this design stays harness-neutral.

## Goals / Non-Goals

**Goals:**

- Make the effective image definition readable by the agent without adding a
  host mount, credential, bridge, or image rebuild dependency.
- Let an agent record a reviewable Containerfile proposal in session state
  while keeping all host image/config writes behind an explicit human CLI
  command.
- Make approval safe against stale proposals, symlinks, invalid images, and
  accidental edits to built-in/base-profile definitions.

**Non-Goals:**

- Auto-applying suggestions or running `podman build` inside `skybox image
  approve`; the existing cache-aware launch path owns builds.
- Suggesting edits to base-profile Containerfiles or arbitrary build-context
  files, or representing a context diff.
- Cross-session suggestion queues, suggestion history, or concurrent pending
  proposals per session.
- Changing the bridge, capability verbs, egress crate layout, mount list, or
  container security flags.

## Decisions

### 1. Deliver the image definition as a launcher descriptor and MCP resource

Add a `skybox-types::session` image descriptor (serialized JSON in a new
`SKYBOX_IMAGE` environment variable) constructed by the launcher from the
planned image, alongside `SKYBOX_EXPORTS`. It contains:

- image name and reference, and the kind (`builtin`, `containerfile`, or
  `prebuilt`);
- the resolved context path for local builds;
- an ordered `containerfiles` list: an optional `base` entry (profile id, path,
  content) followed by the top-level `image` entry (path, content), with one
  `editable` target identity;
- a snapshot digest (SHA-256) of the editable top-level Containerfile content
  (or the reference for a prebuilt image);
- when the container has a known session, the path-identical suggestion file
  location under session data.

The descriptor content is read on the host from the same plan `prepare_image`
uses, bounded to 4 KiB per Containerfile and 96 KiB for the whole serialized
descriptor so JSON escaping and both base+top-level entries still fit safely
below Linux `MAX_ARG_STRLEN` (~128 KiB) for the `--env SKYBOX_IMAGE=...` argv
string. Oversized or over-budget definitions report no inline content rather
than blocking launch. Add the descriptor to `ContainerSpec` and hash it into
`spec_fingerprint`, so a recreated container always receives the current
snapshot. `skybox-mcp` parses it strictly and lists `skybox://containerfile` as
a second read-only resource next to `skybox://exports`; reading it returns the
JSON descriptor. It needs no bridge
and no credential. Prebuilt images return the reference and an empty
`containerfiles` list. One-off `skybox opencode` containers get the descriptor
for visibility, but only known-session contexts include a suggestion target.

Alternatives considered:

- **Mount the Containerfile read-only into the container.** Rejected: it adds a
  host file mount and widens the mount allowlist; built-in definitions under
  the install prefix are not currently mounted, and the runtime directory is
  reserved for the bridge socket. It also complicates multiple files for a
  base chain.
- **Read host files directly from the agent side.** Rejected: host image
  definitions live outside the project/session mounts, and allowing the shim to
  follow host paths would create a path escape surface.
- **Write a copy into the writable session home.** Rejected: the agent could
  edit it and confuse it with the live launch snapshot, and the copy would not
  necessarily update with container recreation.

Reopen if a harness cannot expose MCP resources to its model (then add a
read-only file in a dedicated non-runtime path), or if Containerfile chains
outgrow an environment descriptor (then use a dedicated launcher-owned
read-only descriptor file mount).

### 2. Record suggestions locally in session state, not through the bridge

`skybox-mcp` adds one local tool, `suggest_containerfile`, to `tools/list`
alongside the bridge capability tools. `tools/call` dispatches it locally
without a bridge; it writes only the suggestion file named by the launcher
descriptor under the session data directory. Arguments are a complete proposed
top-level Containerfile (bounded, non-empty) and a short summary (bounded).
The tool embeds the descriptor's target identity and snapshot digest in the
suggestion JSON and writes atomically (temp file plus rename) after checking
that the target path is inside the session suggestion location and is not a
symlink. It never reads or modifies host config or image files. When the
container has no session suggestion target, the tool returns a clear tool
error and writes nothing. The descriptor is snapshot state, so the resource is
updated by container recreation after an approved rebuild.

The bridge is deliberately not used: it is opt-in GitHub authority with fixed
verbs, while suggestions need no credential or network access and must work
when `--bridge` is absent. Letting the shim write only within the already
agent-writable session data directory does not widen host authority; the host
still treats the suggestion as untrusted input.

Alternatives considered:

- **Have the agent write a conventional file through ordinary tools.** Rejected:
  every harness would need prompt instructions and exact JSON/digest
  construction; a local tool gives one validated, discoverable path.
- **Add a bridge verb.** Rejected: requires `--bridge`, mixes local image
  configuration with GitHub credentials/fixed verbs, and violates the principle
  that bridge authority is for remote capabilities.
- **Let the tool write the host image definition directly.** Rejected: removes
  the human approval boundary.

Reopen if another harness cannot call local MCP tools (then document a plain
file protocol the host still validates identically).

### 3. Human review and approval semantics in `skybox-cli`

Add `skybox image suggestions|diff|approve|reject` subcommands. Pending
suggestions are read from the target session's data directory using the same
target resolution as `skybox unmount`/`session delete` (cwd/subdirectory,
project path, session id; unknown or ambiguous targets refuse). Suggestion
JSON validation rejects symlinks, non-regular files, unknown fields, missing
fields, and oversized fields. `suggestions` lists all pending entries across
session records; `diff` prints the summary, target image, destination rule, and
a unified-style line diff of the top-level Containerfile without writing. A
stale proposal (current image, reference, source path, or snapshot digest no
longer matches) still renders in `diff` with an explicit stale/current-mismatch
warning so the human can inspect it; `approve` refuses stale suggestions without
changes. `reject` removes only the suggestion.

`approve` runs entirely on the host and does not invoke Podman:

1. Resolve the target session record, reload and validate config, and resolve
   the session's effective image exactly as launch does.
2. Re-plan that image and compare the proposal's image, reference, editable
   source path, and snapshot digest with the current plan. Any mismatch is a
   stale suggestion and is refused without changes.
3. Validate the proposed Containerfile text: non-empty/bounded, parseable
   leading `# skybox-base:` directive, and a resolvable base profile when one is
   declared. Base-profile files remain read-only; only the top-level
   Containerfile is replaced.
4. Choose the destination:
   - **User Containerfile definition** (discovered directory or config
     Containerfile): atomically replace the planned top-level Containerfile in
     place (temp file in the same directory plus rename), refusing symlinks.
     The context directory and unrelated files are untouched.
   - **Built-in or prebuilt image**: materialize a new user image under
     `$XDG_CONFIG_HOME/skybox/images/<new-name>/Containerfile`. The name is
     `--as <name>` when supplied, otherwise `<image>-custom`; it must pass image
     name validation, not be reserved/duplicate/existing, and the new directory
     is created only after validation. Record the new image name as the
     session's `image_override` in the host-only record so this session uses it
     on the next launch; package-installed and base files are never modified.
5. Remove the pending suggestion only after a successful write/record update.
   Any failure leaves the suggestion intact and reports an actionable error.

Approval intentionally does not build or start anything: the next `skybox`
launch always invokes the local build (relying on Podman's layer cache and
image-ID recreation), and `approve` stays usable without Podman preflight.

Alternatives considered:

- **Overwrite built-in definitions under the install prefix.** Rejected:
  package-owned files, usually root-owned, and mutating them breaks package
  integrity. Materializing a user image preserves the built-in contract.
- **Edit `config.json` or project image mapping during approval.** Rejected:
  user Containerfile edits already affect the definition; for built-ins a
  session-scoped override is the least surprising, narrowest change and
  matches existing `--image` semantics.
- **Apply suggestions through a patch format or auto-generate context changes.**
  Rejected: full top-level file replacement is simple to validate and show;
  context changes are out of scope and harder to review safely.
- **Build during approve for early failure feedback.** Rejected: requires
  Podman/preflight and duplicates launch build ownership; next launch already
  validates/builds before starting a container.

Reopen if users want to promote a materialized image to project/global config
(then extend config CLI), or if approvals need to edit base profiles explicitly
(a separate, broader base-override design).

## Risks / Trade-offs

- **Stale suggestion after image edits** -> approval re-plans and compares
  target/source/digest; refuses and keeps the suggestion for inspection.
- **Descriptor environment size** -> bounded Containerfile content (4 KiB per
  file, 96 KiB serialized descriptor, safely below the ~128 KiB argv/env
  argument limit); oversized or over-budget content is reported as unavailable
  instead of blocking session launch.
- **Single pending suggestion per session; latest tool call overwrites** ->
  simple state and tests; the human always inspects the current diff before
  approval, and reject clears it.
- **Materialized built-in suggestion changes only one session** -> documented
  in output and README; selecting another image/project remains explicit config.
- **Agent can create suggestion files directly, bypassing the tool** -> host
  validation treats the JSON as untrusted and still requires human approval;
  forged fields cannot target another image because approval derives the target
  from the session and checks the digest.
- **Approved user Containerfile is not syntax-checked beyond base directive** ->
  next launch's build fails cleanly before session state/container changes;
  approval does not claim to build.

## Migration Plan

Additive over the current containerized model. No record version bump or data
migration is needed. Existing containers gain the descriptor env on their next
recreation because it is part of the spec fingerprint; existing session data
gains a `suggestions/` path on demand. Rollback simply stops exposing the
resource/tool: extra env/descriptor data and pending suggestion files are
ignored, and only an approved built-in/prebuilt suggestion has changed
`image_override` and created a user image, which remain valid user-controlled
state.
