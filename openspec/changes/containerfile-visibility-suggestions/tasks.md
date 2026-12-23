# Tasks

## 1. Descriptor vocabulary and strict parsing

- [x] 1.1 Add the image descriptor types, suggestion schema/constants, and strict JSON parse/format helpers for `skybox-types::session` (image name/reference/kind, context, ordered base+top-level Containerfiles with `editable` target, snapshot digest, optional session suggestion path, bounded Containerfile/summary sizes); verify with unit tests covering local chain, standalone, prebuilt, and rejection of missing/unknown/oversized fields.
- [x] 1.2 Add shared validation helpers for suggestion payloads (version, target identity, digest, summary, non-empty bounded Containerfile, no unexpected fields) and verify round-trip and malformed-input tests pass in `skybox-types`.

## 2. Launcher descriptor, suggested path, and container propagation

- [x] 2.1 Expose the planned image definition from `images.rs` so the launcher can build a descriptor from the same `ImagePlan` (including the optional base profile) while retaining `prepare_image` behavior; verify `cargo test -p skybox-cli images` covers descriptor construction for built-in, discovered/config user, standalone, and prebuilt images.
- [x] 2.2 Add `image_descriptor` to `ContainerSpec`, pass it as the `SKYBOX_IMAGE` environment variable, and include it in `spec_fingerprint`; verify `podman.rs` tests assert the env value and that changing the descriptor changes the fingerprint without adding mounts.
- [x] 2.3 Populate the descriptor for persistent session and one-off `skybox opencode` container specs, creating the path-identical session suggestion location only for known sessions and refusing symlinked/foreign-owned suggestion paths; verify unit/fake-Podman tests cover both known-session and no-session one-off specs.
- [x] 2.4 Document in `README.md` that agents (and host users) can inspect the effective image definition via the descriptor/resource, including base-profile and prebuilt behavior; verify the documented `skybox`/MCP description matches the implemented resource and `nu --ide-check 100 README.md` reports no nushell errors.

## 3. MCP resource and local suggestion tool

- [x] 3.1 Add the `skybox://containerfile` resource to `skybox-mcp` from the `SKYBOX_IMAGE` descriptor, listed alongside `skybox://exports` and readable without a bridge or credential; verify MCP unit tests cover resource listing, reading local/prebuilt descriptors, missing/invalid descriptor errors, and no bridge call.
- [x] 3.2 Add the local `suggest_containerfile` tool (arguments: proposed Containerfile and summary) that validates input, uses the descriptor's suggestion location/digest, writes atomically without symlink traversal, and returns an approval-required message; verify unit tests cover no-bridge operation, oversized/empty/malformed input leaving prior proposal intact, and no-session errors.
- [x] 3.3 Update `skybox-mcp` instructions and tests so the capability bridge tool list remains exact while the resource/tool surface is advertised; verify `cargo test -p skybox-mcp` and the existing capability tool tests pass.
- [x] 3.4 Document the `skybox://containerfile` resource and `suggest_containerfile` tool in `README.md` (including that only a human host command can apply a suggestion); verify the docs match the MCP names and include the approval command flow.

## 4. Host review and approval CLI

- [x] 4.1 Add host-side suggestion loading/validation from the target session's data directory (strict regular-file/no-symlink/size/schema checks) plus line-diff rendering; verify unit tests cover valid loading, symlink/foreign/oversized/corrupt refusal, and diff output.
- [x] 4.2 Implement `skybox image suggestions`, `diff`, `reject`, and `approve [--as <name>]` dispatch with session target resolution, help text, and refusal of unknown/ambiguous/extra arguments; verify CLI unit/fake-Podman tests cover listing, diff no-write, reject, and refusal paths.
- [x] 4.3 Implement approval revalidation (current config/session effective image, plan/reference/source path, snapshot digest, base-directive validity) and atomic in-place replacement for user Containerfiles; verify tests cover successful replacement, stale/definition-changed refusal, invalid directive refusal, and base-profile immutability.
- [x] 4.4 Implement materializing built-in/prebuilt suggestions as new user images (`--as` or `<name>-custom`), conflict/reserved/invalid-name refusal, and recording the session `image_override`; verify tests cover created `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile`, no install-prefix writes, no Podman invocation, and rollback/no-change on failure.
- [x] 4.5 Update `README.md` and `AGENTS.md` invariants for the approval boundary (agent suggestion writes are session-scoped; host CLI applies after human approval; no new mount/bridge/egress; base profiles and built-ins stay immutable) and verify `nu --ide-check 100 README.md` and documented commands parse.

## 5. Integration and verification

- [x] 5.1 Extend the fake-Podman container integration tests to cover a session receiving the image descriptor and a suggestion round trip (agent writes suggestion, host approves user Containerfile in place, next launch rebuilds/recreates while preserving state); verify `cargo test -p skybox-cli --test container_sessions` passes.
- [x] 5.2 Run `cargo test --workspace`, `mise run check-egress`, and `mise exec -- openspec validate containerfile-visibility-suggestions --strict`; verify all pass and `skybox-mcp`/`skybox-cli` introduce no egress or `Command`/network I/O in `skybox-mcp`.

## 6. Review follow-up

- [x] Split image descriptor/suggestion types and tests, CLI descriptor/approval/diff/table/atomic helpers, MCP image/suggestion modules, and suggestion integration tests into focused files under the 1k-boundary guidance; verified with `cargo test --workspace`.
- [x] Lower inline descriptor content bound to 4 KiB per Containerfile and cap the serialized descriptor at 96 KiB below Linux `MAX_ARG_STRLEN`, with boundary tests; oversize/over-budget content omits inline content while preserving the full-file digest.
- [x] Make `skybox image diff` render stale suggestions with an explicit stale/current-mismatch warning while `skybox image approve` still refuses them; verified by integration tests.
- [x] Compute descriptor validation before session directory/state creation in `launch` and `opencode_command` so failures remain before-state-change refusals.
- [x] Restore `AGENTS.md` OpenSpec/node/nu/packaging guidance, add delta spec `## Purpose` sections, and update README/design bounds and stale-diff contract.
- [x] Deduplicate resolved pending-suggestion context/destination handling, shared bounded content reading, shared atomic write/replace helper, shared table formatting, and remove the unused `prepare_image` wrapper.

## Workflow follow-up

- Archive the change after review and implementation are complete.
