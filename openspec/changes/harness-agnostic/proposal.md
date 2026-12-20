# Proposal

## Why

Skybox's isolation boundary, session/state model, image selection, bridge, and
`skybox-mcp` shim are already harness-neutral, but the launcher and shared
agent layer are hardcoded to OpenCode. Users cannot choose another agent
harness without patching the CLI, and adding one later would scatter
OpenCode-specific paths through session setup, container mounts, and chat
launch. Generalizing the harness boundary now keeps future agents contained
and makes pi a first-class test case that the abstraction works for a non-
OpenCode agent.

## What Changes

- Introduce a small built-in harness registry in `skybox-cli` with two
  built-in harnesses: `opencode` (default, preserving current behavior) and
  `pi`. Each harness descriptor owns its binary/argv, shared-layer layout and
  bootstrap files, session mount targets, environment, and explicit CLI name.
- Add harness selection: `default_harness` in `skybox` config and a sticky
  per-session `--harness <name>` override stored in `record.json` (missing
  field means `opencode`). Effective precedence mirrors image selection:
  session override > configured default > `opencode`. Invalid or unknown
  harness names are refused before any state or container change.
- Make the shared agent layer and container setup harness-supplied instead of
  hardcoded: shared mounts, mount-target placeholders in session/image homes,
  bootstrap MCP registration, chat command, and one-off session-container
  commands come from the selected harness descriptor. Include the harness
  identity and its mounts/environment in the container fingerprint so switching
  harness recreates the session container while preserving state.
- Keep the explicit agent-side CLI pattern generic: `skybox agent <harness>
  <args>` runs that harness's CLI in a container context (reusing a matching
  running session container or using a one-off container), including
  `skybox agent opencode ...` and `skybox agent pi ...`; existing
  `skybox opencode <args>` remains a compatibility alias for
  `skybox agent opencode <args>`. Reuse of a running session container checks
  the session's harness label so an explicit CLI never runs the wrong harness
  in another harness's container. Plain `skybox` launches the effective harness
  chat client and still rejects implicit harness flags.
- Add pi support: shared layer under `$XDG_DATA_HOME/skybox/agent/pi/` mounted
  writable at `<session-home>/.pi/agent` (with global `AGENTS.md` read-only),
  bootstrap `mcp.json` registering `skybox` as the `/usr/local/bin/skybox-mcp`
  stdio server, and per-session pi session storage via the session home so
  histories are not shared across sessions.
- Ship a built-in `pi` image definition (Arch base with Node.js/npm and a
  pinned pi package) alongside the existing `default` OpenCode image; image
  selection remains independent, and an image must provide the selected
  harness binary.
- Keep `skybox-bridge`, `skybox-mcp`, `skybox-policy`, `skybox-egress`, the VM
  subsystem, mount allowlist, and container security flags unchanged.
- **Supersedes/narrows:** narrows the `containerized-skybox` wording that the
  session runs OpenCode to "the selected built-in harness"; keeps D1's
  supersession, the `keep-id` accepted fail-open trade-off, D2 (no W^X
  denial), D12/D21/D22 fixed bridge verbs and host-recorded allowlist/remote,
  D14 egress split, D17 version source, and D8/D11/D15/D18 VM behavior.
- **Out of scope (deferred):** user-defined harness descriptors in
  `config.json`; additional built-in harnesses; per-project harness mapping;
  multiple harnesses/sessions in one project; harness-specific egress policy;
  changing the bridge or MCP protocol.

## Capabilities

### New Capabilities

- `agent-harnesses`: built-in harness selection, validation, persistence, and
  the harness-neutral shared agent layer, container mounts/environment, chat,
  and explicit CLI behavior for `opencode` and `pi`.

### Modified Capabilities

- `skybox`: chat launch runs the effective harness rather than always OpenCode;
  implicit harness arguments remain rejected.
- `container-sessions`: session containers run the selected harness and MCP
  children; the shared agent layer is per harness and global `AGENTS.md` stays
  read-only in sessions.
- `agent-images`: built-in definitions cover `default` (OpenCode) and `pi`
  (pi) images, and a selected image must provide the selected harness binary.

## Impact

- **Code:** `crates/skybox-cli/src/{main.rs,podman.rs,agent.rs,config.rs,session.rs}`
  plus a new harness descriptor module; `skybox-types` record constants if the
  record field needs shared constants. No changes to `skybox-bridge`,
  `skybox-mcp`, `skybox-policy`, `skybox-egress`, `skybox-proto`, or `vm/`.
- **Packaging:** add `packaging/images/pi/Containerfile` and install it with
  the existing default image definition; update `packaging/PKGBUILD` and
  `sha256sums`; behavior change bumps the product version from 2.1.0 to 2.2.0.
- **Docs/specs:** `README.md`, `AGENTS.md`, `openspec/config.yaml`, and the
  delta specs/design in this change. Tests cover both harnesses, config/record
  compatibility, mounts/fingerprints, forbidden mounts, and fake-Podman
  integration.
- **No new host mounts, credentials, host toolchains, dependencies, or bridge
  verbs.**
