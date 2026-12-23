# Proposal

## Why

Agents run inside an image whose Containerfile they cannot currently inspect,
so they cannot explain why a tool is missing, adapt to the image's base profile,
or propose useful improvements without asking the human to paste host files.
The image definition is also host-owned configuration: an agent must be able to
suggest a Containerfile change, but only the human should be able to review and
approve writing it.

## What Changes

- Give every session container a read-only snapshot of its effective image
  definition: the selected image name, reference, build context, editable
  top-level Containerfile, and any base-profile Containerfile it extends. The
  launcher passes this as a trusted descriptor (like the existing exports
  descriptor) and `skybox-mcp` exposes it as the read-only MCP resource
  `skybox://containerfile`; prebuilt images report that no local Containerfile
  exists. No new host mount or bridge is added.
- Add a session-local `suggest_containerfile` MCP tool to `skybox-mcp`. It
  records a complete proposed top-level Containerfile plus a short summary in
  the session's data directory, with a snapshot digest of the definition the
  agent saw. It does not touch host image configuration, requires no bridge or
  credentials, and is unavailable outside a known session.
- Add host-only `skybox image` suggestion commands: `suggestions` lists pending
  suggestions, `diff` shows the proposal and unified diff, `approve` applies it,
  and `reject` discards it. Approval revalidates the target session, image, and
  base snapshot; edits a user Containerfile in place atomically, or materializes
  a built-in/prebuilt suggestion as a new user image (`<name>-custom` or
  `--as <name>`) and records it as that session's image override. Base-profile
  files stay read-only and package-built-in files are never overwritten.
- Keep the human approval boundary explicit: agent tools can only write
  suggestion state in session data, and only a human-run host command can write
  `$XDG_CONFIG_HOME/skybox` or a configured user Containerfile. Approval does
  not implicitly build or start a container; the next launch's cache-aware
  local build picks up the change and recreates the container as needed.
- **Supersedes/narrows:** no sandbox-boundary decisions. This narrows the
  `skybox-mcp` role from a read-only capability router to also hold a local,
  unprivileged suggestion writer scoped to session data; capability verbs,
  bridge authority, and the read-only `skybox://exports` resource are unchanged.
  D1/D2, the accepted `keep-id` trade-off, D12/D21/D22, D14, D17, and the VM
  behavior remain in force. Out of scope: editing base profiles, suggesting
  context file contents or `COPY` payloads, automatically applying suggestions,
  building images during approval, approvals without a session, and any new
  bridge verb or network/egress path.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `agent-images`: effective Containerfile visibility through a launcher
  descriptor and `skybox://containerfile` resource, session-scoped suggestion
  recording, and host-side validation/application rules for approved
  suggestions.
- `skybox`: the `skybox image` suggestion command surface and its target,
  refusal, and approval behavior.

## Impact

- **Code:** `crates/skybox-types` (containerfile/suggestion descriptor and strict
  parsing), `crates/skybox-mcp` (new resource, local tool, tests),
  `crates/skybox-cli` (`images.rs` descriptor/plan identity, `podman.rs` env and
  fingerprint, `session.rs` suggestion storage, `main.rs` CLI dispatch and
  approval logic, tests).
- **Packaging:** no new packaged files, dependencies, or image context changes;
  docs/invariants updates only. PRs do not bump versions; the release bump
  happens after merge via `mise run release`.
- **Docs/specs:** `README.md`, `AGENTS.md`, and `openspec/config.yaml`
  invariants describing the descriptor/resource and the human approval
  boundary; delta specs/design/tasks in this change.
- **No new host mounts, credentials, bridge verbs, egress dependencies,
  `Command`/network I/O in `skybox-mcp`, or runtime package installation.**
