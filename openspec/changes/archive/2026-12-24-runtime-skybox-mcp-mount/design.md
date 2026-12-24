# Design

## Context

Image definitions previously coupled user Containerfiles to a skybox-internal
file: the built-in `Containerfile` ran `COPY skybox-mcp`, the package installed
a copy at `/usr/share/skybox/images/default/skybox-mcp`, and user images had to
put the same binary in their build context. The launcher already builds the
container mount list in one place (`podman::run_args`) and controls every
`podman run`, including `skybox opencode` one-off containers.

## Goals / Non-Goals

**Goals:**

- Remove `skybox-mcp` from image build contexts and Containerfiles.
- Give every persistent and one-off container the launcher-matching shim using
  a single host source of truth.
- Keep the mount allowlist explicit, validated, read-only, and single-file.

**Non-Goals:**

- Mounting host toolchains, package managers, or any host `/usr` directory.
- Changing the capability bridge protocol, fixed verbs, or MCP paths.
- Supporting host-to-container cross-architecture emulation.
- Automatically discovering or injecting arbitrary host files.

## Decisions

### Single read-only runtime bind mount

Mount `/usr/bin/skybox-mcp` at `/usr/local/bin/skybox-mcp` with `:ro` in every
container produced by `podman::run_args`. The source is the package's existing
`/usr/bin/skybox-mcp` install; the target is the existing
`CONTAINER_MCP_PATH` used by the default `opencode.json`. This covers the
built-in image, user Containerfile images, prebuilt images, persistent
containers, known-project one-off containers, and standalone one-off
containers without changing image preparation.

The source path is resolved by `podman::skybox_mcp_binary()`:

- default `/usr/bin/skybox-mcp`; `SKYBOX_MCP` is a developer/test override, not
  user configuration;
- validated with `symlink_metadata` as a regular file, not a symlink/directory,
  with at least one execute bit, then canonicalized to an absolute path;
- resolved in both launch and `skybox opencode` paths before image preparation,
  layer initialization, or session state changes, so a missing/bad binary
  refuses cleanly;
- carried in `ContainerSpec.mcp_binary` and included in `spec_fingerprint`, so
  changing the source path recreates a container with stale mounts.

The target path is fixed at `/usr/local/bin/skybox-mcp`; a copy already in an
image at that path is intentionally shadowed by the verified host binary so
the shim version matches the launcher package.

### Packaging and static linking

Stop installing `/usr/share/skybox/images/default/skybox-mcp`; the package
installs only `/usr/bin/skybox-mcp` (plus the built-in
`/usr/share/skybox/images/default/Containerfile`). Remove the `COPY` from the
built-in Containerfile and remove the context-file existence check from
`plan_image`. The built-in image now contains OpenCode and the toolchain, not
the shim.

Because the same host binary runs inside arbitrary user image root filesystems,
`packaging/PKGBUILD` builds `skybox-mcp` with
`RUSTFLAGS='-C target-feature=+crt-static'` into a separate `target-mcp` target
directory using the host Rust target, and installs that static executable as
`/usr/bin/skybox-mcp`. The normal workspace build remains dynamic; only the
centrally packaged shim is static. The package version is bumped to 2.1.0.

### Security and boundary implications

The shim was already untrusted transport running with the agent; binding the
host file read-only changes availability/delivery, not authority. The mount is
one validated regular executable file, not a directory; `/usr` itself, host
homes, SSH keys, credentials, and toolchains remain unmounted. The source is
host-user-controlled via the package/environment, but the launcher runs as the
same user and does not grant the container any new write authority. This
narrowly supersedes the blanket "no `/usr` mounts" invariant in `AGENTS.md` and
`openspec/config.yaml`; no other host `/usr` path may be added.

## Alternatives considered

- **Named build context (`--build-context skybox-mcp=...`)**: no context copy,
  but every Containerfile still needs a skybox-specific `COPY --from=skybox-mcp`
  and plain `podman build` outside `skybox` fails without the extra flag.
- **Build secret (`--secret` + `RUN --mount=type=secret`)**: keeps files out of
  the context but requires a writable `RUN` stage and shell/tools, breaking
  scratch/distroless images; also semantically odd for a public binary.
- **Helper image (`COPY --from=localhost/skybox/mcp:<version>`)**: standard
  syntax, but adds an image to build/import/prune, version tag coupling, and
  still requires a Containerfile line.
- **Launcher-owned wrapper stage**: leaves user Containerfiles untouched and
  works with any base, but doubles image builds/layers, introduces raw
  intermediate tags and cleanup, and complicates prebuilt-image update
  semantics.
- **Temporary copy/symlink into the user context**: mutates or races with the
  user's directory and changes build-context semantics; rejected.
- **Dynamic host binary**: would fail against images with different or
  incompatible libc (for example musl or older glibc), so the package shim is
  statically linked.
- **Keep baking into images**: status quo pain; leaves prebuilt images broken
  and forces every Dockerfile/Containerfile to manage a skybox-internal file.

## Risks / Trade-offs

- Static glibc binaries assume a compatible CPU architecture and kernel; cross-
  architecture container execution is out of scope (the package and host are
  same-arch).
- The mount shadows any image-provided `/usr/local/bin/skybox-mcp`, which is
  intentional for version consistency; a custom implementation belongs at a
  different command path in `opencode.json` rather than inside the mounted
  target.
- Static linking requires the Arch build environment's gcc/glibc static
  libraries; package build verification must run on a normal Arch build host.

This choice would be revisited if arbitrary per-image opt-out shims or
multi-architecture images become requirements; a per-image helper or wrapper
stage could then replace the unconditional bind mount without changing the
bridge protocol.
