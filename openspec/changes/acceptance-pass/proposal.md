# Proposal

## Why

Carry forward the unfinished release-acceptance checklist from `commitments.md`
so the remaining fresh-box verification and manual-by-design setup are tracked
as an active OpenSpec change rather than a separate root document.

## What Changes

- Move the unticked acceptance checks for releases `1.2.0-3` through `1.10.0`,
  the untested mount paths, and the manual setup steps into `tasks.md`.
- No product behavior changes; this is documentation/tracking migration only.

## Capabilities

None — tracking migration only (`skip_specs: true`).

## Impact

- Replaces the root `commitments.md`; git history keeps the original wording.
