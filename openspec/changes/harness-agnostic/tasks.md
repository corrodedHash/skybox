# Tasks

## 1. Harness registry, config, and record selection

- [x] 1.1 Add a built-in harness descriptor registry in `crates/skybox-cli` with an `opencode` descriptor preserving current shared paths, placeholders, env, binary, and argv; verify with unit tests asserting the descriptor values and that unknown names are rejected.
- [x] 1.2 Add `default_harness` to the config schema and validation (default `opencode`), updating the schema doc and unit tests for default, valid configured name, and unknown/invalid name refusal before filesystem checks.
- [x] 1.3 Add optional `harness_override` to `record.json` parsing/writing (missing/null means no override) and preserve existing records; verify with session record round-trip, missing-field legacy record, and invalid-type tests.
- [x] 1.4 Add `--harness <name>` / `--harness=<name>` to the launcher flags, validate before preflight/state changes, persist the override in the session record, and resolve effective harness as override > `default_harness` > `opencode`; verify with main unit tests for parsing/precedence and invalid-name refusal.
- [x] 1.5 Add the effective harness to `skybox list` output and document the selection fields in `README.md` and `AGENTS.md`; verify existing list integration tests are updated and pass, and docs use valid nushell examples where commands appear.

## 2. Harness-neutral shared layer, mounts, and CLI execution

- [x] 2.1 Generalize `AgentLayer` and bootstrap-file logic to iterate a harness descriptor's shared files/mounts/targets while preserving OpenCode's existing host paths and defaults; verify existing agent tests plus new tests for non-overwrite and symlink rejection across two descriptors.
- [x] 2.2 Move session-home placeholder creation and standalone one-off mount-target expectations to harness descriptors; verify tests create OpenCode placeholders as before and create descriptor-provided placeholders for a second harness.
- [x] 2.3 Replace fixed shared mounts/env in `ContainerSpec` with descriptor-derived mounts/env while keeping `run_args` as the single mount generator; include harness name, mounts/modes, and harness env in the fingerprint and `skybox.harness` label; verify podman unit tests for both descriptors and forbidden-mount regression checks.
- [x] 2.4 Generalize chat `podman exec`, known-session exec, and one-off commands to use the selected harness binary/argv, dispatching `skybox agent <harness> <args>` from the registry while preserving `skybox opencode` as a compatibility alias and guarding running-container reuse by harness label; verify main/podman unit tests for argv and help hints, and verify unknown first arguments are rejected without state changes.
- [x] 2.5 Add fake-Podman integration coverage that switching the effective harness recreates the container with new mounts/env/label while preserving session state; verify with `cargo test -p skybox-cli --test container_sessions`.
- [x] 2.6 Update `README.md` harness/CLI/container-mount sections and `AGENTS.md` invariants to describe descriptor-derived mounts and environment; verify docs match tested argv/mount behavior and any `nu` examples pass `nu --ide-check`.

## 3. Pi built-in harness

- [x] 3.1 Add the `pi` descriptor with shared layer `$XDG_DATA_HOME/skybox/agent/pi` mounted at `<session-home>/.pi/agent`, read-only global `AGENTS.md`, bootstrap `mcp.json` registering `skybox` at `/usr/local/bin/skybox-mcp`, `auth.json`, placeholders, and `PI_CODING_AGENT_SESSION_DIR` pointing at per-session state; verify unit tests for bootstrap content, non-overwrite, symlink refusal, env, mounts, and argv.
- [x] 3.2 Add fake-Podman integration tests for a first pi launch, `skybox agent pi` in a matching running session and as a standalone one-off, wrong-harness guard, per-session pi session-dir env, and forbidden host mounts; verify with `cargo test -p skybox-cli --test container_sessions`.
- [x] 3.3 Document pi setup and usage in `README.md` (shared layer, MCP registration, paired `pi` image selection, `skybox agent pi`, override behavior) and update `AGENTS.md`; verify documented commands and paths match the tested descriptor and integration assertions.

## 4. Images, packaging, and failure diagnostics

- [x] 4.1 Add `packaging/images/pi/Containerfile` (Arch base, Node.js/npm, pinned pi package, non-root agent user, pi mount-target placeholders, no credentials and no `skybox-mcp`) and install it from `packaging/PKGBUILD` via the distinct `Containerfile.pi` source name; verify the installed definition exists in package layout tests/files, does not copy `skybox-mcp`, and `sha256sums` matches the source contents.
- [x] 4.2 Add `pi` to built-in image validation/planning (`BUILTIN_IMAGES` and management) while keeping `default` unchanged and user image names validated; verify config/image-plan unit tests cover `pi` planning, reserved names, and rejection of `default`/`pi` user definitions.
- [x] 4.3 Map a missing harness binary in the selected image to a clear failure diagnostic naming the harness binary without host fallback; verify with a fake-Podman failure integration test and by inspecting the failure message.
- [x] 4.4 Document the built-in `pi` image and harness/image independence in `README.md` and packaging notes; verify the documented image name and selection commands match `config.rs` and the Containerfile install path.

## 5. Release and verification

- [x] 5.1 Update `openspec/config.yaml` project context and `AGENTS.md` one-line invariants for harness selection, per-harness shared layers, and pi; verify `openspec validate --all --strict` passes with the change artifacts.
- [x] 5.2 Bump the product version from 2.1.0 to 2.2.0 and refresh packaging metadata (`Cargo.toml`, `Cargo.lock`, `packaging/PKGBUILD` `pkgver`/`pkgrel`/checksums, install list) per D17; verify by checking versions agree and the release script succeeds.
- [x] 5.3 Run the full Rust workspace/container tests and packaging/OpenSpec checks: `cargo test --workspace`, `cargo test -p skybox-cli --test container_sessions`, `openspec validate --all --strict`, and `nu --ide-check` on documented nushell snippets; verify all pass.
