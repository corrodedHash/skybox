# Spec Delta

## ADDED Requirements

### Requirement: Session-container VM SSH access

The system SHALL make disposable VM SSH access work from inside a session
container while `skybox vm up`/`down` remain human-run on the host. Each
session SHALL receive only an explicit per-session staged copy under its
read-only runtime mount `/run/skybox/vm`; the host VM SSH tree, host `~/.ssh`,
and VM host-only state MUST NOT be mounted, and host `~/.ssh/config` MUST NOT
be modified.

#### Scenario: Agent uses ssh inside the session container
- **WHEN** a VM is ready and the user launches or reuses a session container
- **THEN** the session runtime directory contains a staged `vm/` snapshot with the container-facing config and per-run key/`known_hosts`, the session home's `.ssh/config` includes `/run/skybox/vm/config` while preserving session-local lines, and the agent inside the container can run `ssh vm` and `ssh vm-<id>` for ready guests.

#### Scenario: Host SSH configuration is untouched
- **WHEN** the user runs `skybox vm up` or `skybox vm down` with or without existing host `~/.ssh/config` content
- **THEN** the host `~/.ssh/config` is not read or changed, `VM_AGENT_USER`/`VM_AGENT_HOME` do not redirect ownership, and SSH files are written directly as the invoking user.

#### Scenario: Session snapshots refresh and clean up
- **WHEN** the user runs `skybox vm up`, `skybox vm down <id>`, or `skybox vm down --all`
- **THEN** every existing session runtime `vm/` snapshot is refreshed so new aliases appear and stopped guests disappear, other guests remain, and `skybox unmount` or `skybox session delete` removes the staged snapshot.

#### Scenario: Only the guest port range is reachable from the container
- **WHEN** a session container starts with a configured VM port range (`VM_SSH_PORT`..`VM_SSH_PORT_MAX`, default `4097..4197`)
- **THEN** it maps only that port range from container loopback to host loopback via rootless pasta `-T`, while libvirt/passt and the guest SSH forward remain bound to host `127.0.0.1` and are not reachable from the host LAN or unrelated containers.

## MODIFIED Requirements

### Requirement: Human-bridged capabilities only

The system SHALL expose GitHub write actions only through the human-owned
`skybox-bridge`, using a credential-free `skybox-mcp` shim and fixed validated
verbs over a session-scoped Unix socket. `/run/skybox` SHALL expose only the
bridge socket plus any explicit per-session staged `vm/` VM SSH snapshot;
bridge state, credentials, origins, and audit log SHALL stay host-only. The
allowlist comes from the launcher record and the remote from a host snapshot.

#### Scenario: No capability without a bridge
- **WHEN** no `skybox --bridge` session bridge is running
- **THEN** the agent-facing MCP shim still advertises the capability tools and answers a capability call with a no-bridge error instead of failing the MCP server.

#### Scenario: Export allowlist and recorded remote
- **WHEN** the agent invokes a capability verb
- **THEN** the bridge resolves `repo` against the human launcher's recorded exported project(s) for that session, accepts subdirectories, rejects paths outside them (including session worktrees), and rejects any remote that does not match the `remote.origin.url` snapshot taken on the host at session launch.

#### Scenario: Socket-only bridge exposure
- **WHEN** a session container is created with a bridge
- **THEN** the runtime directory mounted at `/run/skybox` contains only the session's bridge socket plus, when VMs are used, that session's staged `vm/` snapshot; bridge state, origin snapshots, credentials, and audit log remain on the host outside the container mounts, and one bridge/socket belongs to that session.

#### Scenario: Fixed verbs and argv-only execution
- **WHEN** the agent calls `open_pr`, `list_issues`, `get_issue`, or `create_issue`
- **THEN** the bridge validates the fixed verb's arguments, rejects unknown verbs or unsafe values, and invokes `git`/`gh` with an argument vector and no shell.

#### Scenario: Open pull request validation
- **WHEN** the agent calls `open_pr`
- **THEN** the branch must exist locally, use an allowed prefix (`feat/`, `fix/`, `docs/`, `chore/`, `refactor/`, `test/`, `perf/`, `build/`, `ci/`, or `style/`), differ from the default branch, not already exist on the recorded remote at a different commit, and any optional `base` must be a valid existing remote branch different from `branch`; otherwise the bridge refuses without pushing.

#### Scenario: Issue verbs are bounded
- **WHEN** the agent calls `list_issues`, `get_issue`, or `create_issue`
- **THEN** `list_issues` bounds `state` to open/closed/all and `limit` to 1–100, `get_issue` requires a valid issue number, and `create_issue` requires a single non-blank title line and bounded Markdown body sent on stdin.

#### Scenario: Same-uid peer is an accepted limitation
- **WHEN** the agent connects to the session bridge under `--userns=keep-id`
- **THEN** `SO_PEERCRED` reports the human uid and is not used to distinguish the sandboxed agent from human processes; the bridge still validates verbs, the recorded allowlist, and the recorded remote, and the socket is exposed only to the intended session.

#### Scenario: Unmount revokes capability immediately
- **WHEN** the session is closed with `skybox unmount`, deleted, or its exported-project record is removed while a bridge is running
- **THEN** subsequent capability calls for that session are refused or impossible because the container/bridge is stopped and the bridge re-reads the recorded allowlist on every call.

### Requirement: Disposable VM lifecycle

The system SHALL provide `skybox vm up`, `skybox vm down`, and `skybox vm list` as human-run lifecycle commands for disposable libvirt guests that do not change the skybox boundary. The session container SHALL be the intended SSH client, with per-session staged access and scoped loopback reachability as specified by Session-container VM SSH access.

#### Scenario: Multiple independent guests
- **WHEN** the user runs `skybox vm up` more than once
- **THEN** each run gets its own ed25519 key, known_hosts entry, `Host vm-<id>` ssh alias, ssh port, and libvirt domain; inside a session container `ssh vm-<id>` works for each ready guest and `skybox vm list` reconciles runs, and concurrent lifecycle changes serialize on a lock.

#### Scenario: Human-run boundary
- **WHEN** the sandboxed agent tries to run `skybox vm up` or `skybox vm down`
- **THEN** it fails at preflight because the sandbox has no `/dev/kvm` and no sudo, while the guest has no host filesystem or host credentials.

#### Scenario: Teardown
- **WHEN** the user runs `skybox vm down <id>` or `skybox vm down --all`
- **THEN** the selected guest is powered off, undefined, and its run directory, host/container per-run key material, and staged session entries are removed without affecting other guests, and when no ready runs remain the container-facing config and session aliases are empty.
