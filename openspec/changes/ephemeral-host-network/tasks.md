# Tasks

## 1. Network policy config and CLI

- [x] 1.1 Add `network` (`open` default / `host-only`) and `host_loopback_ports` validation to `Config` in `crates/skybox-cli/src/config.rs`, rejecting unknown modes, non-integer/out-of-range ports, duplicates, and unknown fields before any state or image work. Verify with unit tests for defaults, valid config, and each invalid shape.
- [x] 1.2 Extend `skybox config get|set|unset --global network` in `config_cli.rs` with atomic validation and update behavior, including default reporting and unset refusal when unset. Verify with existing-style unit tests in `config_cli.rs`.
- [x] 1.3 Parse leading `skybox --network <open|host-only>` and repeatable `--host-port <port>` flags in `main.rs`, validating mode/port values and refusing `--host-port` when the effective mode is `open` before image preparation or state changes. Verify with `parse_flags`/validation unit tests and a fake-Podman refusal test.
- [x] 1.4 Update `README.md` config schema/CLI flag docs for the network settings and flags with valid `nu` examples, and confirm the examples parse-check (`nu --ide-check 100` when available) and the config shape matches the implemented parser.

## 2. Host-only and open container network argv

- [x] 2.1 Add an effective `NetworkPolicy` to `ContainerSpec` in `podman.rs` and include it in `spec_fingerprint`; keep `open` emitting the existing `--network=pasta:-T,<vm-range>` argv unchanged. Verify with unit tests asserting open argv is unchanged and policy changes alter the fingerprint.
- [x] 2.2 Implement `host-only` pasta argv: IPv4-only, outbound sockets bound to `127.0.0.1`, DNS/ICMP/UDP disabled, one `-T` per allowed host-loopback TCP port, and no implicit VM SSH range. Verify with `podman.rs` unit tests asserting each option, the absence of the VM range, presence of per-port forwards, and rejection of host-network/open-loopback-wide options.
- [x] 2.3 Apply the configured network policy to `skybox opencode` one-off containers while keeping running-session `exec` behavior intact, and verify with fake-Podman integration tests for host-only standalone one-off and running-session exec.

## 3. Ephemeral runtime layout and lifecycle

- [x] 3.1 Add ephemeral path helpers in `paths.rs` for `$XDG_RUNTIME_DIR/skybox/ephemeral/<e-session-id>/{data,state,runtime,...}` and a distinct ephemeral container/session identity (`e-<session-id>`, container `skybox-e-<session-id>`). Verify with unit tests that ephemeral paths are under the runtime root, distinct from persistent session paths, and derive the expected container name.
- [x] 3.2 Implement leading `skybox --ephemeral` launch: refuse `--bridge` before image/state work, use explicit `--image` for the run without reading/writing a persistent image override, ignore persistent records, create fresh ephemeral data/home/worktrees/state/runtime dirs, and mount the runtime home path-identically. Verify with fake-Podman integration tests for paths/mounts, refusal, image non-stickiness, and untouched persistent record/container.
- [x] 3.3 Implement ephemeral shared-layer isolation: mount existing shared `config/opencode/` read-only without creating/modifying the persistent shared layer, use a fresh empty writable ephemeral auth file, and bootstrap config in the ephemeral runtime tree if shared config is absent. Verify with unit/integration tests that persistent shared auth is not mounted or changed and no persistent agent files are created.
- [x] 3.4 Implement ephemeral cleanup after chat exit (success and error) and stale-container/runtime cleanup on the next ephemeral launch, removing the ephemeral container and runtime directories without touching persistent sessions. Verify with fake-Podman integration tests for exit cleanup and stale residue replacement.
- [x] 3.5 Ensure ephemeral sessions are absent from persistent `skybox list`/`unmount`/`session delete` records and verify persistent-session coexistence with a fake-Podman integration test.

## 4. Documentation, invariants, and integration checks

- [x] 4.1 Document the local Ollama + ephemeral workflow in `README.md` with valid `nu` examples: host Ollama on `127.0.0.1:11434`, OpenCode provider `baseURL` `http://127.0.0.1:11434/v1`, `skybox --ephemeral --network host-only --host-port 11434` (and config equivalent), plus limitations (no bridge with ephemeral, host-only is not a host-service firewall, project/image cache persistence, tmpfs/swap caveat). Parse-check `nu` examples when `nu` is available.
- [x] 4.2 Update `AGENTS.md` invariants for the opt-in network policy, host-only omission of VM forwarding, and ephemeral runtime-storage exception, keeping packaging/release metadata untouched and explicitly noting that no packaging revision is part of this change.
- [x] 4.3 Run `cargo test --workspace` (or `mise run test`) and `mise exec -- openspec validate --all --strict`; verify all unit/fake-Podman tests pass and the change validates strictly. Confirm `packaging/`, `flake.nix`, `nix/`, and `Cargo.toml` version remain unchanged.

## 5. Live rootless Podman/pasta verification

> Note: this container environment has no rootless Podman/pasta host, so tasks
> 5.1–5.3 remain unverified. `host-only` is gated by a fail-closed preflight
> capability check on the installed `pasta` helper until verified live.

- [ ] 5.1 On a real rootless Podman host, verify `host-only` with `--host-port 11434`: Ollama on host `127.0.0.1:11434` is reachable at container `http://127.0.0.1:11434`, an unlisted host-loopback port is not reachable through the forwarded path, and off-host TCP/UDP/ICMP/DNS attempts fail (including DNS queries). If the installed pasta cannot satisfy this, record the failure and make `host-only` fail closed with a diagnostic.
- [ ] 5.2 On a real rootless Podman host, verify a persistent container recreates once when switching `open` <-> `host-only` while preserving session state, and verify `open` mode still maps the VM SSH range while `host-only` does not.
- [ ] 5.3 On a real rootless Podman host, verify `skybox --ephemeral` creates no persistent XDG session/agent files, mounts a fresh empty auth file without touching persistent shared auth, removes the container and runtime directories on exit, and preserves a persistent session for the same project.

## Workflow follow-up

- Archive this change after implementation, tests, docs, and live verification are complete and reviewed.
