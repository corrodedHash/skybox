# Spec Delta

## ADDED Requirements

### Requirement: VM host-only XDG state and SSH storage

The VM lifecycle SHALL keep host-only state under
`$XDG_STATE_HOME/skybox/vm` (or `VM_STATE`) and SSH material under
`$XDG_DATA_HOME/skybox/vm/ssh`. SSH material MUST NOT live under
container-mounted `skybox/agent/` or `skybox/sessions/`; the invoking user's
files MUST be written without sudo, and the host `~/.ssh/config` MUST NOT be
modified.

#### Scenario: Default XDG layout
- **WHEN** the user runs `skybox vm up` on a system with no `opencode-agent` account
- **THEN** state and per-run original keys are written under `$XDG_STATE_HOME/skybox/vm`, copied keys, `known_hosts`, status, and generated host/container SSH configs are written under `$XDG_DATA_HOME/skybox/vm/ssh` without sudo and without creating host credentials under `skybox/agent/` or `skybox/sessions/`, and the host `~/.ssh/config` is untouched.

#### Scenario: VM_STATE override
- **WHEN** `VM_STATE` is explicitly set
- **THEN** the state directory uses that override while SSH material stays under `$XDG_DATA_HOME/skybox/vm/ssh`.

#### Scenario: Legacy VM data is preserved
- **WHEN** legacy `$XDG_STATE_HOME/opencode-vm`, `~/.ssh/opencode-vm`, `/var/lib/opencode-agent`, or `/var/lib/opencode-vm` data exists
- **THEN** VM commands do not silently migrate or delete those legacy locations; cleanup is manual except for normal per-run teardown.
