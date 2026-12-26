# Proposal

## Why

The shared `$XDG_DATA_HOME/skybox/agent/config/opencode/` directory is mounted
read-write into every session container. Agents can therefore edit the shared
OpenCode configuration, MCP registration, agent/command/skill definitions, and
other files there, and those edits silently persist into every other project's
sessions. In practice agents have changed shared agent definitions and global
instructions while working in a project, which is confusing: the session-local
`AGENTS.md` is in the project, but the global `AGENTS.md` and shared config live
in a different host-owned layer that is meant to be curated by the human.

The human owns the shared agent layer. It should be editable on the host and
read-only inside containers, while provider authentication stays writable so
`skybox opencode auth login` still persists across sessions.

## What Changes

- Mount the shared `$XDG_DATA_HOME/skybox/agent/config/opencode/` directory
  read-only (`ro`) at `<session-home>/.config/opencode` in every persistent
  session container and every one-off `skybox opencode` container. The global
  `AGENTS.md` inside that directory is therefore read-only as part of the
  directory mount; remove the separate per-file `AGENTS.md` read-only mount.
- Keep the shared provider auth file `$XDG_DATA_HOME/skybox/agent/opencode/auth.json`
  mounted read-write (`rw`) at `<session-home>/.local/share/opencode/auth.json`
  so logins persist across sessions and projects.
- Remove the now-redundant `AGENTS.md` placeholder creation in the session home;
  the shared config directory mount covers the target path.
- Shared config/MCP/global-instruction edits happen on the host under
  `$XDG_DATA_HOME/skybox/agent/config/opencode/`. Commands that only read that
  config (for example `skybox opencode mcp list`) continue to work inside
  containers, but config-mutating commands such as `skybox opencode mcp add`
  cannot persist changes because the shared config directory is read-only.
- Update the mount fingerprint by removing the extra `AGENTS.md` path and
  changing the config mount mode, so existing containers are recreated once
  with the new read-only mount while preserving session state.
- Update `README.md`, `AGENTS.md`, `openspec/config.yaml`, and the
  `container-sessions`/`skybox` specs; add/adjust unit and fake-Podman
  integration assertions for the read-only config mount, writable auth mount,
  and absence of the separate `AGENTS.md` mount.

## Supersedes / narrows

- Narrows the archived `containerized-skybox` design decision 4 and its
  accepted risk "Shared agent config is writable by the agent": OpenCode
  configuration, MCP registration, agent/command/skill definitions and the
  global `AGENTS.md` are host-owned and read-only in containers; provider auth
  remains writable for login persistence.
- Narrows the `containerized-skybox` task claim that `skybox opencode mcp add`
  writes shared config from session containers: shared configuration is edited
  on the host instead.
- D1/`keep-id`, D2 (no W^X denial), D12/D21/D22 bridge authority, D14 egress
  split, D17 version source, and the VM invariants remain unchanged; the mount
  allowlist is unchanged in paths and only the shared config mode becomes
  read-only.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `container-sessions`: shared OpenCode config (including global `AGENTS.md`)
  is mounted read-only in persistent and one-off containers; provider auth
  stays writable and shared config is edited on the host.
- `skybox`: explicit `skybox opencode <args>` uses the shared config read-only
  and provider credentials writable; config-mutating commands are host-side
  edits rather than container writes.

## Impact

- **Code:** `crates/skybox-cli/src/{podman.rs,main.rs}` and tests in
  `crates/skybox-cli/src/podman.rs` and
  `crates/skybox-cli/tests/container_sessions.rs`.
- **Docs/specs:** `README.md`, `AGENTS.md`, `openspec/config.yaml`, and this
  change's delta specs/design.
- **Out of scope:** changing image definitions or packaging, mounting host
  `~/.config/opencode`, making provider auth read-only, changing the bridge or
  `skybox-mcp`, changing session state layout, adding host toolchain mounts,
  and bumping product version/`pkgrel`.
