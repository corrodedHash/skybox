# Tasks

## 1. Egress remote diagnostics

- [x] 1.1 In `crates/skybox-egress/src/lib.rs`, add `Output::remote_detail()` and `Output::is_ssh_auth_failure()` with unit tests for SSH public-key rejection, missing/refusing agent markers, non-authentication `fatal:`/`ssh:` failures, and boilerplate-only fallback; verify with `cargo test -p skybox-egress --lib`.
- [x] 1.2 In `crates/skybox-bridge/src/pr.rs`, route recorded-remote `ls-remote` probes and `push` failures through a shared helper that returns the host ssh-agent/`ssh-add` refusal for SSH authentication failures and preserves the context prefix with the meaningful Git line otherwise; add fake-tool fixture tests (update `FAKE_TOOLS` in `crates/skybox-bridge/src/main.rs`) for `open_pr` probe failure, `open_pr` push failure, and a non-SSH probe failure; verify with `cargo test -p skybox-bridge`.

## 2. Documentation and validation

- [x] 2.1 Update `README.md` capability setup/lifecycle text to state that the bridge uses the host ssh-agent and that SSH authentication failures must be fixed on the host (for example with `ssh-add`) before retrying; verify no invalid `nu` snippets were introduced and no stale raw-boilerplate example remains.
- [x] 2.2 Run `cargo test --workspace`, `./scripts/check-egress`, `mise exec -- openspec validate ssh-auth-diagnostics --strict`, and `mise exec -- openspec validate --all --strict`; verify no packaging or release metadata (`packaging/`, workspace version, `pkgrel`) changed.

## Workflow follow-up

- Tick tasks and leave the change active for review unless asked to sync/archive.
- Commit code, docs, and OpenSpec artifacts with a conventional commit subject; do not bump the product version.
