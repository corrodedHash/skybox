# Spec Delta

## MODIFIED Requirements

### Requirement: Persistent session state and explicit deletion

Per-session state for the default persistent session model SHALL live under `$XDG_DATA_HOME/skybox/sessions/<session-id>/` (default `~/.local/share/skybox/sessions/<session-id>/`), owned by the invoking user, and hold session `home/` and `worktrees/`.

#### Scenario: Default state location and ownership
- **WHEN** the first persistent session is created for a project directory
- **THEN** its state directory is created under the XDG data home path for skybox sessions, owned by the invoking user, with `home/` and `worktrees/` inside.

#### Scenario: Container removal preserves state
- **WHEN** the session container is stopped, killed, or removed and `skybox` is run again in the same project without an ephemeral option
- **THEN** the same session state, histories, caches, and user-local installs are present in the new container.

#### Scenario: No automatic cleanup
- **WHEN** a persistent session is no longer running and no explicit deletion command is issued
- **THEN** its state directory remains on disk until the user explicitly deletes the session.

#### Scenario: Ephemeral session is exempt from persistent XDG state
- **WHEN** the user launches a session with the ephemeral option
- **THEN** its per-run data and host state are created under the runtime directory rather than the XDG data and state session roots, and exiting the run removes them.

## ADDED Requirements

### Requirement: Session containers honor the effective network policy

Persistent and one-off session containers SHALL be created with the effective `session-network-policy` network mode and host-loopback ports. The default `open` policy SHALL preserve the existing rootless pasta network and VM SSH range behavior.

#### Scenario: Open is the default
- **WHEN** no network policy is configured or passed
- **THEN** the container uses the existing open rootless pasta network with the configured VM loopback port range.

#### Scenario: Host-only policy is applied
- **WHEN** the effective network policy is `host-only`
- **THEN** the container argv restricts egress to the configured host-loopback TCP ports instead of granting open internet access.
