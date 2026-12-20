# Tasks

## 1. Config CLI and image setting

- [ ] 1.1 Add the `skybox config get|set|unset [--global] <setting> [<value>]` command dispatch, argument parsing, help text, and a logical-setting registry declaring supported scopes and storage mappings. Verify unit tests cover flag placement, unknown settings/flags, missing/extra arguments, and single-scope unsupported-scope refusal without touching config.
- [ ] 1.2 Implement the `image` setting: project-scope `get` using existing longest-prefix selection, exact canonical-project `set`/`unset` under `projects`, and global `default_image` `get`/`set`/`unset` with built-in `default` fallback. Verify unit tests cover canonical/symlinked project paths, protected/missing project directories, inherited-prefix get/unset, and exact-entry preservation.
- [ ] 1.3 Implement validated atomic config updates: load existing JSON or start empty when missing, mutate only the targeted value, validate the candidate through `Config::parse` (including unknown image/name/path and malformed-config refusal), preserve unrelated entries, resolve existing symlinked regular files, create missing config directories, and replace via temp file + rename. Verify tests assert byte-for-byte unchanged files on failures, created config when missing, preserved unrelated projects/images/defaults, and no Podman/session/record side effects.
- [ ] 1.4 Add an informational stderr note when changing the `image` setting in a project whose existing session record has an `image_override`, without modifying the record or container. Verify a test confirms the override stays effective on resolution and the record bytes are unchanged.

## 2. Documentation and integration verification

- [ ] 2.1 Document `skybox config` usage and project/global image examples in `README.md` and `skybox --help` using valid nushell fences; verify examples parse with `nu --ide-check 100` and match implemented output/errors.
- [ ] 2.2 Run the workspace test suite (`mise run test` or `cargo test --workspace`) and add/extend CLI integration tests with temp XDG paths covering set project/global image, get precedence, unset fallback, invalid-config refusal, and untouched session state; verify all tests pass.

## 3. Release metadata

- [ ] 3.1 Leave the product version untouched in this change (the release step `mise run release` derives it from conventional commits after merge); if packaging files change, refresh `packaging/PKGBUILD` checksums manually per the repository release policy; verify packaging checks pass.

## Workflow follow-up

- Archive the change after all tasks are complete and verification passes; sync the `configuration` capability into the main specs and validate with `openspec validate --all --strict`.
