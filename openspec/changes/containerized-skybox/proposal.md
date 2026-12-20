# Proposal

## Why

The current sandbox needs a dedicated `opencode-agent` OS account, an
`agent-workspace` group, a systemd service, a sidecar, a root-owned coding
root, and one `sudo mount` per project, while toolchains depend on whatever
happens to be installed on the host. A rootless Podman container per session
removes that account/service/mount bookkeeping, gives each session explicit
bind mounts and a reproducible image toolchain, and keeps the human-owned
capability bridge as the only holder of GitHub authority.

## What Changes

- **BREAKING** — Replace the separate `opencode-agent` OS user boundary and
  idmapped export with a rootless Podman container per session using
  `--userns=keep-id`, explicit bind mounts, and the human-owned bridge as the
  boundary. The container gets the project and per-session state at their
  identical absolute host paths, no host home, credentials, or toolchain, and
  its root identity maps to a subordinate uid. No explicit `--uidmap` or
  `:idmap` mounts in v1.
- **BREAKING** — Run OpenCode (TUI and its MCP children) inside the container
  instead of hosting the TUI on the host against a long-lived host
  `opencode serve`. Retire `opencode-agent.service`,
  `/run/opencode-agent/server.json`, `write-sidecar`, `/etc/opencode-agent`,
  the `opencode-agent` account, the `agent-workspace` group,
  `/var/lib/opencode-agent/coding`, the tmpfiles rule, and per-project
  `sudo mount`/`umount` bookkeeping.
- **BREAKING** — Replace the export/CLI model with persistent sessions: state
  under `$XDG_DATA_HOME/skybox/sessions/<session-id>/` (default
  `~/.local/share/skybox/sessions/<session-id>/`), shared per-user agent
  config under `$XDG_DATA_HOME/skybox/agent/`, one logical session per project
  directory in v1, path-identical project and state mounts, container
  kill/remove preserving state, and explicit deletion only. `skybox list`,
  `skybox unmount`, `skybox opencode`, and a new session deletion command work
  on this model; `--unmount` stays refused.
- Add shared agent configuration and a global `AGENTS.md` applied to every
  session, separate from per-session histories, caches, and worktrees; project
  `AGENTS.md` stays in the project tree. OpenCode V2 stores credentials in its
  per-session SQLite database, so keep a shared `auth export` credential
  snapshot, reconcile sessions with it before chat/auth invocations, and
  export changes back afterwards so logins, logouts, and account switches are
  shared without sharing session histories or databases.
- Add built-in container image definitions and user-defined image/Containerfile
  registration in skybox configuration; images are selectable per project tree
  and overridable per session. Toolchains live in images; user-local installs
  live in session state; runtime system package installation is not available.
- Keep `skybox-bridge` human-owned and `skybox-mcp` credential-free inside the
  image. Expose only the session-scoped bridge socket inside the container;
  derive the allowlist from the launcher's record of the session's exported
  project(s) instead of a coding-root mount table; snapshot
  `remote.origin.url` on the host at launch; adapt `skybox://exports` to the
  session's exported project(s). One bridge/socket per session; `SO_PEERCRED`
  no longer distinguishes the agent from the human under `keep-id` (accepted
  limitation, policy stays in the bridge).
- Packaging and migration: depend on rootless Podman, install built-in image
  definitions, remove the service/sidecar/tmpfiles/account/group scaffolding,
  and preserve legacy `/var/lib/opencode-agent` data with manual
  migration/cleanup instructions rather than deleting it on upgrade.
- **Supersedes/narrows existing decisions:** supersedes D1 (OS-user boundary)
  and retires D3 (disk-backed coding root), D5 (hashed coding-root targets),
  D13 (root-owned mount targets), and the mount-table half of D19; narrows D12
  (same human-owned bridge and fixed verbs, session-scoped socket-only
  allowlist and no distinct-uid peer check), D16 (`skybox opencode` now
  container context), D20 (`skybox://exports` session view and new worktree
  path), D6 (package removal migration), and D23 (host-side child still keeps
  cwd tracking while the TUI runs in the container); D2's no-W^X-denial rule
  and D8/D11/D15/D18 VM behavior stand; D14/D17/D21 still hold.
- **Out of scope (deferred):** multiple/named sessions in one project and
  multi-project mounts (v2); VM broker and polkit integration; container egress
  filtering; session garbage collection/size quotas; the option C
  `--uidmap` + `:idmap` hardening upgrade.

## Capabilities

### New Capabilities

- `container-sessions`: rootless per-session container boundary, path-identical
  project/session mounts, persistent session state and reuse, and shared agent
  configuration with global `AGENTS.md`.
- `agent-images`: built-in and user-defined container images, image selection
  and per-session overrides, and the no-host-tooling/no-runtime-packages rule.

### Modified Capabilities

- `skybox`: remove the synthetic-export, live-export, and dedicated-OS-user
  runtime requirements; update chat launch, explicit `skybox opencode`, bridged
  capabilities, and the `skybox://exports` resource for container sessions; add
  the session list/close/delete CLI contract. The VM lifecycle requirement is
  unchanged.

## Impact

- **Code:** `crates/skybox-cli` (session manager, container lifecycle, image
  config/building, CLI commands; removal of mount/sidecar/agent-user code),
  `crates/skybox-policy` (session export allowlist replacing mountinfo/coding
  root resolution; branch/remote/issue policy retained),
  `crates/skybox-bridge` (session socket, host-only allowlist/remote state,
  fixed verbs retained), `crates/skybox-mcp` (fixed session socket and
  session-scoped `skybox://exports`, no mount-table dependency),
  `crates/skybox-types` (capability descriptions/instructions),
  `crates/skybox-egress` (unchanged egress boundary), `scripts/check-egress`.
- **Packaging:** `packaging/PKGBUILD` and `.install`; remove
  `opencode-agent.service`, `write-sidecar`, and `opencode-skybox.tmpfiles`;
  add built-in image definitions and the `skybox-mcp` image build context; add
  the rootless Podman dependency and migration cleanup.
- **Docs:** `README.md`, `AGENTS.md`, `openspec/config.yaml`, the
  `openspec/specs/` behavior contract (synced when this change archives), and
  this change's `design.md` (which records the superseded/narrowed decisions);
  update the acceptance tracking in `openspec/changes/acceptance-pass/tasks.md`.
- **Dependencies/systems:** rootless Podman (plus subuid/subgid and
  newuidmap/newgidmap setup), container image base and OpenCode installation;
  host `opencode`/systemd service/sidecar no longer required for chat.
  Existing `/var/lib/opencode-agent` data is left intact for manual migration
  or removal.
