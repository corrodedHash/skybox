# Tasks

## 1. Host-only server state

- [x] 1.1 Add private server state handling under the session's host-only state directory (`server.json` plus `server.env`): generate a random password and loopback host port, validate private directories/files against symlinks/foreign ownership, read/corrupt-refuse, and remove on unmount. Verify with unit tests in `crates/skybox-cli/src/server.rs` covering creation, `0600` permissions, bad/corrupt/missing-companion state refusal, symlink refusal, and removal via `cargo test -p skybox-cli --lib server`.
- [x] 1.2 Add loopback port allocation/conflict detection and test it in `server.rs`; verify integration test `server_port_conflict_reallocates_on_container_recreation` updates state and reports the new port.

## 2. Container publish mapping

- [x] 2.1 Extend `ContainerSpec` and `run_args` with a server binding: include host/container port in the configuration fingerprint and emit exactly one `--publish 127.0.0.1:<host_port>:4096` only when enabled, keeping existing pasta VM forwarding and all security/mount flags. Verify with `podman::tests` assertions for publish presence/value, one-off no-publish, no wildcard/host-network, and fingerprint sensitivity.
- [x] 2.2 Verify rootless Podman combine behavior is documented as a host smoke-test item; argv tests keep the single loopback publish without widening VM forwarding or host networking.

## 3. In-container server lifecycle and readiness

- [x] 3.1 Implement server probe/stop/start helpers using detached `podman exec` with the private env file (password absent from host argv), `opencode serve --hostname 0.0.0.0 --port 4096` in the container project workdir, stale-process cleanup via a container `/tmp` PID file, and bounded readiness checking through `opencode session list --server http://127.0.0.1:4096`. Verify with fake-podman integration tests for server argv/env-file, readiness probe, healthy reuse, start failure diagnostic, and no password in argv/labels/record/mounts.
- [x] 3.2 Add tests asserting server state and env file are absent from container volume/env arguments, container labels, and `record.json`, and that no password appears in podman invocations; verify via `container_sessions.rs` first-launch and serve tests.

## 4. CLI, host client attachment, and documentation

- [x] 4.1 Implement default `skybox` launch and `skybox serve [--bridge] [--image <name>]`: resolve required host `opencode` before image/state changes, ensure container/server/bridge, launch host `opencode --server http://127.0.0.1:<host-port>` with `OPENCODE_PASSWORD` in child env while keeping skybox foreground pg leader/host cwd, and make `skybox serve` print idempotent connection details and reject extra arguments. Verify with fake-opencode/fake-podman integration tests (`serve_reports_idempotent_endpoint_and_refuses_extra_arguments`, `host_opencode_missing_refuses_before_state_or_container_changes`, `first_launch_creates_session_state_shared_agent_and_expected_container_argv`).
- [x] 4.2 Keep `skybox opencode <args>` in-container (no host opencode), inject `--standalone` for server-backed commands avoiding `service`/`serve` and explicit `--server`/`--standalone`, and clear server state on `skybox unmount` while preserving session data. Verify with `opencode_runs_one_off_container_without_host_opencode_or_sudo`, `podman::tests::opencode_command_avoids_background_service_except_for_service_and_serve`, and `list_unmount_session_delete_and_retired_flag`.
- [x] 4.3 Update `README.md` user manual (requirements, quick start, mounts/network, server state, CLI reference, security model), `AGENTS.md` invariants, `openspec/config.yaml` context, and the change delta specs/design/proposal/tasks for the host TUI + managed server architecture; validate nushell snippets with `nu --ide-check 100` and run `mise exec -- openspec validate opencode-server --strict` eventually after docs.

## 5. Packaging and integration verification

- [x] 5.1 Add host `opencode` runtime dependency to `packaging/PKGBUILD` (bump `pkgrel`, keep sha256sums/images unchanged) and to `nix/package.nix` wrapper PATH; verify no product version bump and no built-in image definition changes.
- [x] 5.2 Run `cargo test --workspace`, `./scripts/check-egress`, `cargo fmt --all -- --check`, and verify the host OpenCode protocol smoke with local `opencode serve` + `opencode session list --server` against a read-only config (what the container uses); note rootless Podman publish smoke if unavailable in this environment.
- [x] 5.3 Confirm scope: changes limited to `crates/skybox-cli`, packaging/Nix host dependency, README/AGENTS/openspec; no version bump or built-in image change.

## Workflow follow-up

- Leave the change active after implementation unless asked to sync/archive; commit code, docs, specs, and packaging with a conventional commit (no version bump).
