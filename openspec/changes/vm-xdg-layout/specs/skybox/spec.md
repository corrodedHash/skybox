# Spec Delta

## ADDED Requirements

### Requirement: VM host-only XDG state and SSH storage

The VM lifecycle SHALL default its SSH owner/identity to the invoking passwd
account and keep host-only state under `$XDG_STATE_HOME/skybox/vm` and SSH
material under `$XDG_DATA_HOME/skybox/vm/ssh`. SSH material MUST NOT live under
the container-mounted `$XDG_DATA_HOME/skybox/agent/` or `skybox/sessions/`
trees, and the invoking user's own files MUST be written without sudo.

#### Scenario: Default account and XDG layout
- **WHEN** the user runs `skybox vm up` without `VM_AGENT_USER` or `VM_AGENT_HOME` on a system with no `opencode-agent` account
- **THEN** preflight accepts the invoking passwd account, state and per-run original keys are written under `$XDG_STATE_HOME/skybox/vm`, and copied keys, `known_hosts`, status files, and the generated SSH config are written under `$XDG_DATA_HOME/skybox/vm/ssh` without sudo and without creating host credentials under `skybox/agent/` or `skybox/sessions/`.

#### Scenario: Explicit overrides
- **WHEN** `VM_STATE`, `VM_AGENT_USER`, or `VM_AGENT_HOME` is explicitly set
- **THEN** the state directory or SSH owner/config home uses that override, SSH material still stays under `$XDG_DATA_HOME/skybox/vm/ssh`, and an override naming a nonexistent account or group fails preflight before changes.

#### Scenario: Legacy VM data is preserved
- **WHEN** legacy `$XDG_STATE_HOME/opencode-vm`, `~/.ssh/opencode-vm`, `/var/lib/opencode-agent`, or `/var/lib/opencode-vm` data exists
- **THEN** VM commands do not silently migrate or delete those legacy locations; cleanup is manual except for normal per-run teardown.

### Requirement: Managed VM SSH config integration

The system SHALL make the invoking user's SSH resolve `vm` and `vm-<id>` from a
generated config under `$XDG_DATA_HOME/skybox/vm/ssh` through a managed block
in the user's `~/.ssh/config`, using absolute key and `known_hosts` paths and
preserving all non-managed config content.

#### Scenario: SSH aliases through a managed Include
- **WHEN** `skybox vm up` makes a guest ready and `~/.ssh/config` already contains unrelated host entries
- **THEN** `~/.ssh/config` keeps its non-managed content and gains a managed Include for the generated config, whose `Host vm` and `Host vm-<id>` blocks use absolute `IdentityFile` and `UserKnownHostsFile` paths under `$XDG_DATA_HOME/skybox/vm/ssh`.

#### Scenario: Teardown cleans managed SSH entries
- **WHEN** the user runs `skybox vm down <id>` or `skybox vm down --all`
- **THEN** the guest is powered off, undefined, its run directory and per-run keys are removed, and the managed SSH config is regenerated; when no ready runs remain the generated config and managed Include are removed while non-managed `~/.ssh/config` content is preserved.
