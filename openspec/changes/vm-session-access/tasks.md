# Tasks

## 1. VM crate: host-untouched storage and container snapshot

- [x] 1.1 Remove host `~/.ssh/config` Include rendering/reading/writing and the `VM_AGENT_USER`/`VM_AGENT_HOME` account/owner machinery; keep `VM_STATE` and direct invoking-user writes; render host and `/run/skybox/vm` container configs plus `container/<id>` key/known_hosts views. Verify `cargo test --manifest-path vm/Cargo.toml` covers host/container render paths, install/cleanup, sentinel host `~/.ssh/config` unchanged, and dry-run no-writes.
- [x] 1.2 Refresh existing session runtime `vm/` snapshots from `skybox vm up` and `down` using an atomic per-session swap, remove per-run host/container files on down, and keep warnings for broken sessions non-fatal. Verify vm tests assert snapshot config/key copy, stale run removal, empty container config after last run, and host SSH sentinel preservation.
- [x] 1.3 Update `vm/README.md` for container client, staging layout, retired overrides, network range, host opt-in `ssh -F`, and legacy host-block note; keep all `nu` examples parseable with `nu --ide-check 100`.

## 2. Session container staging and scoped reachability

- [x] 2.1 Add launcher staging: session home managed `Include /run/skybox/vm/config` preserving session-local content, copy canonical `container/` snapshot into `<runtime>/vm` on session/one-off start, clean it on unmount/delete, and include the pasta range in container args/fingerprint. Verify fake-Podman integration test asserts staging, host `~/.ssh/config` untouched, no host VM SSH tree mount, `--network=pasta:-T,4097-4197`, and cleanup on unmount.
- [x] 2.2 Add rootless pasta `-T` range mapping (`VM_SSH_PORT`..`VM_SSH_PORT_MAX`, default `4097..4197`) to container run argv without `--network=host`/host-loopback-wide options; keep QEMU/passt forward bound to host `127.0.0.1`. Verify podman unit tests assert the network arg, no LAN-wide options, and fingerprint sensitivity; add `passt` to the Nix wrapper PATH.
- [x] 2.3 Update `README.md`, `AGENTS.md`, `openspec/config.yaml`, and `acceptance-pass` VM items (5.2/5.4 plus end-to-end container-to-VM coverage) for per-session staging, host SSH untouched, scoped reachability, and retired overrides.

## 3. OpenSpec and verification

- [x] 3.1 Keep `vm-xdg-layout` delta reconciled (no host `~/.ssh/config` requirement or `VM_AGENT_*` scenarios; partial-supersession note) and record new change `vm-session-access` delta/design/tasks.
- [x] 3.2 Run `cargo test --workspace`, `cargo test --manifest-path vm/Cargo.toml`, `mise run check-egress`, `nu --ide-check 100` on documented `nu` blocks touched, and `mise exec -- openspec validate --all --strict`; verify all pass. Do not bump `[workspace.package].version` or `pkgrel`.
