# Spec Delta

## Purpose

Define how the Arch package install hooks report preserved legacy pre-container
data during install, upgrade, and removal without adding noise for systems that
no longer have that data.

## ADDED Requirements

### Requirement: Legacy migration notices depend on legacy data existence

The Arch package install hooks SHALL print legacy migration instructions on
install or upgrade only when `/var/lib/opencode-agent` exists, and SHALL remain
silent about legacy migration when it does not. Removal SHALL mention preserved
legacy `/var/lib/opencode-agent` data only when that directory exists. Hooks
MUST still never delete `/var/lib/opencode-agent`, and the idempotent cleanup
of retired service, account, group, and sidecar scaffolding MUST remain
unchanged.

#### Scenario: Migrated system upgrades without legacy data

- **WHEN** the package is installed or upgraded on a system where
  `/var/lib/opencode-agent` does not exist
- **THEN** the hooks perform the idempotent legacy scaffolding cleanup without
  creating `/var/lib/opencode-agent` and print no legacy migration or cleanup
  instructions.

#### Scenario: System with preserved legacy data is reminded

- **WHEN** the package is installed or upgraded while `/var/lib/opencode-agent`
  exists
- **THEN** the hooks leave the directory untouched and print the manual
  migration instructions pointing at the shared agent layer.

#### Scenario: Removal reports legacy data only when present

- **WHEN** the package is removed and `/var/lib/opencode-agent` exists
- **THEN** the removal hook preserves it and prints the deliberate manual
  cleanup command.

#### Scenario: Removal without legacy data stays silent about it

- **WHEN** the package is removed and `/var/lib/opencode-agent` does not exist
- **THEN** the removal hook prints no legacy migration or legacy-data cleanup
  message and still reports remaining VM data only when `/var/lib/opencode-vm`
  exists.
