# Proposal

## Why

The containerized upgrade has been out long enough that v1 users have migrated,
but `opencode-skybox.install` still prints the full legacy migration block on
every install and upgrade and the legacy-data notice on every removal. That is
noise for users with no legacy state, while users who still have
`/var/lib/opencode-agent` benefit from the instructions.

## What Changes

- Make the install hook's legacy migration instructions conditional on
  `/var/lib/opencode-agent` existing, so installs and upgrades are silent for
  migrated and fresh systems.
- Make the removal hook's legacy-data notice conditional on the same directory
  existing.
- Keep the silent, idempotent legacy scaffolding cleanup and the policy of
  never deleting `/var/lib/opencode-agent` or `/var/lib/opencode-vm`
  automatically.
- Update the README migration/removal text and bump `pkgrel` for the
  packaging-only change.

## Capabilities

### New Capabilities

- `packaging`: Arch package install/upgrade/removal hook messaging for
  preserved legacy pre-container data.

### Modified Capabilities

- None.

## Impact

- **Packaging:** `packaging/opencode-skybox.install`, `packaging/PKGBUILD`
  (`pkgrel` only; no source or checksum change).
- **Docs/specs:** `README.md`, `AGENTS.md` invariant wording if needed, this
  change's artifacts and the `packaging` delta spec.
- **Unchanged:** cleanup logic that removes retired service/account/group/
  sidecar scaffolding, legacy-data preservation, Nix packaging, and the
  containerized runtime.
