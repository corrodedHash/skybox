# skybox Specification

## Purpose

Define the user-facing and safety-critical behavior of opencode-skybox: exporting a project directory to a sandboxed OpenCode agent, managing agent sessions and aliases, brokering GitHub capabilities through a human-owned bridge, and running disposable test VMs.

## Requirements

### Requirement: Export project into the synthetic server workspace

The system SHALL export the invoked project directory into the agent's synthetic server workspace as an idmapped bind mount, so the agent can edit existing files while files it creates are stored as the invoking user.

#### Scenario: First launch in a project
- **WHEN** the user runs `skybox` in a project directory with the agent server available
- **THEN** the project appears under `/var/lib/opencode-agent/coding/<name>` as an idmapped bind mount where the user's files are writable by `opencode-agent`, the mapped gid is the service's effective group, and files created by the agent are stored owned by the user.

#### Scenario: Second launch reuses an existing export
- **WHEN** the same project directory is already exported and the user runs `skybox` again
- **THEN** the system reuses the existing mount and reports that it is already mounted instead of creating a duplicate.

#### Scenario: Basename collision or reserved target name
- **WHEN** a different source already uses the clean basename target, or the project basename is `worktrees` or `.bridges`
- **THEN** the system mounts at a deterministic `<basename>-<sha256[:8]>` target for the project realpath.

### Requirement: List and unmount live exports

The system SHALL list live exports and unmount a chosen export by project name, agent-side path, host path, or current directory.

#### Scenario: List exports
- **WHEN** the user runs `skybox list`
- **THEN** the system prints each live idmapped mount under the coding root with its agent-side project name and, when resolvable, its host source path.

#### Scenario: Unmount by handle
- **WHEN** the user runs `skybox unmount` in an exported directory or `skybox unmount <project>` with a listed name, agent-side path, or host path
- **THEN** the system removes that export, names processes still holding it, and falls back to a lazy unmount when the mount is pinned.

#### Scenario: Retired flag is refused
- **WHEN** the user runs `skybox --unmount`
- **THEN** the system rejects the flag and prints the `skybox unmount [project]` hint without unmounting anything.

### Requirement: Isolated agent runtime

The system SHALL run the OpenCode server as the dedicated `opencode-agent` OS user, with the OS user and exported mounts as the containment boundary and systemd hardening only as defense-in-depth.

#### Scenario: Service identity and sidecar
- **WHEN** the service is active
- **THEN** `opencode serve` runs as `opencode-agent` with group `agent-workspace`, and `/run/opencode-agent/server.json` is owner `opencode-agent:agent-workspace` mode `0640` with the server URL, password, and projects root.

#### Scenario: Writable and executable memory is allowed
- **WHEN** tools inside the sandbox use JIT or writable-plus-executable memory, such as V8/WASM, `hk`, or `gdb`
- **THEN** `MemoryDenyWriteExecute` is not enabled and those tools run unless blocked by another documented limit.

### Requirement: Launch the agent chat client as a child

The system SHALL mount the project, health-check the server, and launch the OpenCode chat client as a child process on the agent-side path without forwarding OpenCode flags.

#### Scenario: Chat launch keeps terminal cwd tracking
- **WHEN** `skybox` launches the chat client in a project
- **THEN** `skybox` stays the foreground process-group leader with its cwd in the host project while the child `opencode` process chdirs into the export and receives `--server` plus the agent-side path.

#### Scenario: OpenCode arguments are not forwarded
- **WHEN** the user passes an OpenCode flag or subcommand other than an explicit skybox command to plain `skybox`
- **THEN** the system rejects it instead of forwarding it to OpenCode.

### Requirement: Explicit agent-side OpenCode CLI

The system SHALL provide `skybox opencode <args>` as the explicit CLI for commands that must run as `opencode-agent` in the agent's home.

#### Scenario: Agent configuration commands
- **WHEN** the user runs `skybox opencode auth login`, `skybox opencode mcp add ...`, or another agent-side command
- **THEN** the command runs as `opencode-agent` with `HOME` set to the agent home and reads or writes the agent's configuration and credentials rather than the user's.

#### Scenario: Agent-side CLI works with the service stopped
- **WHEN** the user runs `skybox opencode --help` while `opencode-agent.service` is stopped
- **THEN** the command still runs as `opencode-agent` without requiring the server.

### Requirement: Human-bridged capabilities only

The system SHALL expose GitHub write actions only through the human-owned `skybox-bridge`, using a credential-free agent-side MCP shim and a fixed set of validated verbs over a Unix socket.

#### Scenario: No capability without a bridge
- **WHEN** no `skybox --bridge` bridge is running
- **THEN** the agent-facing MCP shim still advertises the capability tools and answers a capability call with a no-bridge error instead of failing the MCP server.

#### Scenario: Export allowlist and recorded remote
- **WHEN** the agent invokes a capability verb
- **THEN** the bridge resolves `repo` to a live idmapped export under the coding root owned by the bridge user and rejects any path or remote that does not match the remote.origin.url snapshot recorded by `skybox` at export time.

#### Scenario: Fixed verbs and argv-only execution
- **WHEN** the agent calls `open_pr`, `list_issues`, `get_issue`, or `create_issue`
- **THEN** the bridge validates the fixed verb's arguments, rejects unknown verbs or unsafe values, and invokes `git`/`gh` with an argument vector and no shell.

#### Scenario: Open pull request validation
- **WHEN** the agent calls `open_pr`
- **THEN** the branch must exist locally, use an allowed prefix (`feat/`, `fix/`, `docs/`, `chore/`, `refactor/`, `test/`, `perf/`, `build/`, `ci/`, or `style/`), differ from the default branch, not already exist on the recorded remote at a different commit, and any optional `base` must be a valid existing remote branch different from `branch`; otherwise the bridge refuses without pushing.

#### Scenario: Issue verbs are bounded
- **WHEN** the agent calls `list_issues`, `get_issue`, or `create_issue`
- **THEN** `list_issues` bounds `state` to open/closed/all and `limit` to 1–100, `get_issue` requires a valid issue number, and `create_issue` requires a single non-blank title line and bounded Markdown body sent on stdin.

#### Scenario: Unmount revokes capability immediately
- **WHEN** an export is unmounted while a bridge is still running
- **THEN** subsequent capability calls for that repository are refused because the bridge re-reads the live mount table on every call.

### Requirement: Read-only live-exports MCP resource

The system SHALL expose `skybox://exports` as a read-only MCP resource listing live exports without requiring a bridge or credential.

#### Scenario: List exports resource
- **WHEN** an MCP client reads `skybox://exports`
- **THEN** the shim returns the live exports with project name, agent-side path, and host source when resolvable, and does not expose worktrees under `coding/worktrees/` or add any write verb.

### Requirement: Disposable VM lifecycle

The system SHALL provide `skybox vm up`, `skybox vm down`, and `skybox vm list` as human-run lifecycle commands for disposable libvirt guests that do not change the skybox boundary.

#### Scenario: Multiple independent guests
- **WHEN** the user runs `skybox vm up` more than once
- **THEN** each run gets its own ed25519 key, known_hosts entry, `Host vm-<id>` ssh alias, ssh port, and libvirt domain; `skybox vm list` reconciles runs, and concurrent lifecycle changes serialize on a lock.

#### Scenario: Human-run boundary
- **WHEN** the sandboxed agent tries to run `skybox vm up` or `skybox vm down`
- **THEN** it fails at preflight because the sandbox has no `/dev/kvm` and no sudo, while the guest has no host filesystem or host credentials.

#### Scenario: Teardown
- **WHEN** the user runs `skybox vm down <id>` or `skybox vm down --all`
- **THEN** the selected guest is powered off, undefined, and its run directory and per-run key are removed without affecting other guests.
