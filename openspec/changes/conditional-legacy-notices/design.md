# Design

## Context

See `proposal.md`. `packaging/opencode-skybox.install` calls `cleanup_legacy`
unconditionally in `post_install`, `post_upgrade`, and `post_remove`, preserves
`/var/lib/opencode-agent`, and prints `print_migration_instructions` on every
install/upgrade. `post_remove` prints a legacy-data notice unconditionally
while already gating its `/var/lib/opencode-vm` notice on directory existence.

## Goals / Non-Goals

**Goals:**

- Keep the migration/cleanup guidance available exactly while legacy data
  remains on the machine.
- Make the hook silent about legacy data on migrated and fresh systems without
  a future removal deadline.
- Keep silent scaffolding cleanup and preservation rules unchanged.

**Non-Goals:**

- Deleting `cleanup_legacy` or retired-path cleanup now.
- Auto-migrating or auto-deleting `/var/lib/opencode-agent`.
- Changing README migration instructions or Nix packaging.

## Decisions

### 1. Gate printed legacy guidance on directory existence

In `post_install` and `post_upgrade`, call `print_migration_instructions` only
when `[ -d /var/lib/opencode-agent ]`. In `post_remove`, print the legacy-data
preservation notice only under the same guard, matching the existing
`/var/lib/opencode-vm` check.

Keeping the block unconditional was rejected because it spams every migrated
user on every update. Deleting the guidance entirely was rejected because a
remaining legacy directory (or restored backup) still needs the manual
migration paths and deliberate cleanup command without digging through the
README. Existence gating is self-retiring: once the user removes the directory,
the messages disappear with no further package change. A fixed release horizon
was rejected because it is another date to remember for no benefit.

### 2. Keep idempotent scaffolding cleanup

`cleanup_legacy` still runs on install/upgrade/removal. It is idempotent and
cheap, prevents stale retired unit/account/sidecar remnants after direct
upgrades from cached pre-2.0 packages, and never touches `/var/lib/opencode-agent`.
Removing it was rejected for this packaging-only noise cleanup.

### 3. Packaging revision

This is a packaging-only change: `pkgrel` increments by one and the existing
`sha256sums` remain valid because neither source Containerfile changes.

## Risks / Trade-offs

- [Remaining legacy directory keeps printing migration guidance on upgrades]
  → Intended while legacy data exists; the user removes it deliberately with
  the printed command.
- [Directory check uses `/var/lib/opencode-agent` only] → Matches the
  preservation policy for that path; VM data has its own gated notice.
