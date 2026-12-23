# Tasks

## 1. Conditional legacy notices in packaging hooks

- [x] 1.1 In `packaging/opencode-skybox.install`, guard `print_migration_instructions` in `post_install` and `post_upgrade` with `[ -d /var/lib/opencode-agent ]`, and guard the `post_remove` legacy-data preservation notice the same way while keeping `cleanup_legacy` and VM-data gating unchanged; verify `sh -n packaging/opencode-skybox.install` passes and a fixture-based hook run (with the path substituted in a temp copy) shows the migration block only when the legacy directory exists and removal stays silent otherwise.
- [x] 1.2 Bump `pkgrel` in `packaging/PKGBUILD` by one for this packaging-only change without touching `source=()` or `sha256sums`; verify `pkgver` still derives from `Cargo.toml`, `pkgrel` increments, and the two checksums still match `sha256sum` of the packaged Containerfiles.

## 2. Documentation and verification

- [x] 2.1 Update `README.md` legacy migration/removal wording to state that migration and cleanup instructions are printed only while `/var/lib/opencode-agent` exists; verify the documented `nu` fence still has no invalid syntax (or no nu example changed) and grep finds no unconditional-print claim.
- [x] 2.2 Run `mise exec -- openspec validate conditional-legacy-notices --strict` and `mise exec -- openspec validate --all --strict`; verify the new change passes (pre-existing unrelated validation warnings, if any, are reported explicitly).

## Workflow follow-up

- Tick tasks and leave the change active for review unless asked to sync/archive.
- Commit the packaging, docs, and OpenSpec artifacts with a conventional commit subject; do not bump the product version.
