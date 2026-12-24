# Tasks

## 1. Host-only server state

- [ ] 1.1 Add private server state handling under the session's host-only state directory (`server.json` plus any private env file): generate a random password and loopback host port, validate private directories/files against symlinks and foreign ownership, read/corrupt-refuse, and remove on unmount. Verify with unit tests covering creation, `0600` permissions, bad/corrupt state refusal, symlink refusal, and removal, run via `cargo test -p skybox-cli`.
- [ ] 1.2 Add port allocation that prefers an available `127.0.0.1` port and handles a stored port becoming unavailable on recreation; verify tests cover allocation and conflict fallback and confirm no non-loopback bind path exists.

## 2. Container publish mapping

- [ ] 2.1 Extend `ContainerSpec` and `run_args` with an optional server binding: include the host port in the configuration fingerprint and emit exactly one `--publish 127.0.0.1:<host_port>:4096` only when enabled, keeping the existing `--network=pasta:-T,...` VM argument and all current security/mount flags. Verify with `podman::tests` assertions for default (no publish), enabled (one loopback publish), no wildcard/host-network/extra port, and changed fingerprint on port change.
- [ ] 2.2 Verify the publish argument works with the existing explicit rootless pasta network argument on real rootless Podman; if Podman cannot combine them, implement the scoped pasta loopback forward in the same network argument and update the argv tests. Verify the server is reachable at `127.0.0.1:<port>` from the host and not bound to a non-loopback interface, while the VM forwarding argument is unchanged.

## 3. In-container server lifecycle and readiness

- [ ] 3.1 Implement server start/ensure/restart helpers using detached `podman exec` with the private env file (password absent from host argv), `opencode serve --hostname 0.0.0.0 --port 4096` in the container project workdir, stale-process cleanup, and bounded readiness checking through the in-container OpenCode CLI with the session password. Verify with fake-podman tests for start argv, no password in argv/labels, readiness retry, restart of a dead/unhealthy process, and non-zero failure diagnostics with no success output.
- [ ] 3.2 Add tests asserting the server state and env file are absent from container volume/env arguments, container labels, and `record.json`, and that no host `opencode` command is invoked; verify with the fake-podman argv/state logs.

## 4. CLI, chat attachment, and user documentation

- [ ] 4.1 Add `skybox serve [--bridge] [--image <name>]` dispatch, usage text, argument validation, container/session/bridge setup, idempotent endpoint/password output, and recreate-when-required behavior. Verify with CLI fake-podman tests for successful serve output, same endpoint/password on repeat calls, extra-argument refusal before changes, container recreation preserving session data, bridge opt-in behavior, and failed server startup exit status.
- [ ] 4.2 Wire `skybox` chat launch to ensure the enabled server and run the in-container TUI with `opencode --server http://127.0.0.1:4096` plus the private password env when server state exists, keep launch unchanged without server state, and clear server state on `skybox unmount` (delete already removes session state). Verify with CLI tests for attached-client exec arguments, unchanged default chat behavior, unmount cleanup with preserved session data, and multi-session isolation.
- [ ] 4.3 Document `skybox serve`, host client connection with `OPENCODE_PASSWORD`/`opencode --server`, lifecycle/window-management usage, container-recreation and unmount behavior in `README.md`, and record the loopback-server exception and host-only server state in `AGENTS.md`; validate every nushell snippet with `nu --ide-check 100` and confirm `mise exec -- openspec validate --all --strict` passes.

## 5. Integration verification

- [ ] 5.1 Run the full `skybox-cli` test suite and an end-to-end fake-podman scenario covering default no-publish, serve/repeat/restart/recreate, chat attach, unmount/delete, secret confinement, and session isolation; verify all pass and existing CLI/container tests remain green.
- [ ] 5.2 Perform a host rootless Podman smoke test (or document the exact environment limitation if unavailable): `skybox serve` in a project, connect with host `opencode --server` and the printed password, confirm only a `127.0.0.1` listener, verify chat attaches when enabled, then `skybox unmount` and confirm the listener/server state is gone; verify session data remains.
- [ ] 5.3 Confirm scope: the diff touches only `crates/skybox-cli`, `README.md`, `AGENTS.md`, and `openspec`; `skybox-bridge`, `skybox-mcp`, `skybox-policy`, `skybox-egress`, `skybox-proto`, `vm/`, images, `packaging/PKGBUILD`, `flake.nix`/`nix/`, and release version metadata are untouched (no `pkgrel`/version bump in this feature PR).

## Workflow follow-up

- After implementation and verification, archive this change with the OpenSpec archive workflow and confirm the `opencode-server` and `container-sessions` specs are synced.
