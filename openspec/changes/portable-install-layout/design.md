# Design

## Context

`crates/skybox-cli` currently hardcodes the Arch package's `/usr` paths in four
modules: `DEFAULT_VM` in `main.rs`, `DEFAULT_BRIDGE` in `bridge.rs`,
`DEFAULT_SKYBOX_MCP` in `podman.rs`, and `DEFAULT_IMAGES_DIR` in `images.rs`.
Those paths are not user-configured; runtime environment variables only exist
as developer/test overrides. A distribution that installs the same binaries
and image definitions under another prefix currently has to set those overrides
on every invocation and cannot override the VM or bridge paths without
changing its wrapper.

## Goals / Non-Goals

**Goals:**

- One compile-time source of truth for installed binary and built-in image
  paths, parameterized by a build-time prefix (`SKYBOX_PREFIX`, default
  `/usr`).
- Preserve exact current behavior for the default `/usr` prefix and keep all
  existing runtime overrides and validation semantics unchanged.
- Make the host `skybox-mcp` shim mount source prefix-relative while keeping the
  mount itself one validated read-only regular executable file.

**Non-Goals:**

- Changing `packaging/PKGBUILD`, the Arch package layout, version, or `pkgrel`.
- Runtime relocation via `SKYBOX_PREFIX` or other prefix environment variables.
- Resolving binaries relative to the running executable, `PATH`, or wrappers.
- Supporting several install prefixes from one build.
- Changing container flags, mount targets, bridge verbs, or the security
  boundary.

## Decisions

### Compile-time install layout in `install.rs`

`crates/skybox-cli/src/install.rs` owns the only install-path derivation:

- `InstallLayout::from_prefix(prefix)` validates that the prefix is absolute
  and free of `.`/`..` components, then derives `$prefix/bin/skybox`,
  `$prefix/bin/skybox-bridge`, `$prefix/bin/skybox-mcp`,
  `$prefix/bin/skybox-vm`, and `$prefix/share/skybox/images`.
- `InstallLayout::compiled()` reads the compile-time `SKYBOX_PREFIX` via
  `option_env!`; unset or empty uses `/usr`. `layout()` returns it for the
  launcher modules. The effective prefix is validated by a compile-time
  assertion, so a relative or traversal prefix fails the build instead of
  producing cwd-dependent paths.
- One `install::env_path_override_or` helper resolves the `SKYBOX_VM`,
  `SKYBOX_BRIDGE`, `SKYBOX_MCP`, and `SKYBOX_IMAGES_DIR` non-empty developer/test
  overrides against the compiled defaults, keeping empty-string semantics
  identical across all callers. Existing `skybox-mcp` validation (regular
  non-symlink executable, canonicalized) is unchanged.
- With no `SKYBOX_PREFIX`, every derived path is identical to the previous
  hardcoded `/usr/...` value, so the Arch package and user behavior do not
  change.

### Prefix-relative runtime shim source

`podman::skybox_mcp_binary()` resolves `SKYBOX_MCP` if set and non-empty,
otherwise `install::layout().skybox_mcp_binary()`. The mount target stays fixed
at `/usr/local/bin/skybox-mcp` in the container, and that source path is
already part of the container mount fingerprint, so containers created against
a different prefix recreate as needed. The security invariant is unchanged:
one validated regular executable file read-only, never a directory or symlink,
and no host `/usr` or toolchain directory mounts.

## Alternatives considered

- **Executable-relative defaults (`std::env::current_exe`)**: rejected. The
  running path depends on how the binary was invoked (symlink/wrapper/`PATH`),
  which makes mount identity and fingerprinting invocation-dependent and opens
  a wrapper/symlink path redirection concern. It also cannot locate the
  share-prefix image definitions reliably when binaries are symlinked
  individually. Reopen only if a layout-free relocatable tarball that cannot
  set build variables becomes a requirement.
- **Runtime `SKYBOX_PREFIX` environment variable**: rejected. Packaging layout
  is fixed when the package is built; a runtime prefix variable would let the
  environment redirect binary and image selection, add another override that
  must be validated consistently, and weaken the current explicit
  per-binary developer overrides. Reopen only if distributions need to relocate
  an installed build without rebuilding and the override is given comparable
  validation and documentation.
- **Separate constants per module kept in sync**: rejected. It duplicates the
  prefix rule across four files and caused the original hardcoded paths; one
  layout type makes tests and future path changes consistent.
- **`PATH`-based discovery**: rejected. The launcher must run the matching
  packaged bridge/VM/MCP companion and must not pick up an unrelated `PATH`
  binary; the fixed compiled path preserves package version consistency.

## Risks / Trade-offs

- Changing the prefix requires rebuilding the crate with `SKYBOX_PREFIX` set;
  that is how distribution builds work and the value becomes part of the
  binary. Reopen if packages require a runtime-reconfigurable prefix.
- Runtime overrides still take precedence over compiled defaults, so a stray
  environment variable can shadow the compiled layout under a custom prefix;
  this preserves existing developer/test behavior and is documented in the
  code as test/developer-only.
- Existing tests that assumed `/usr` must compare against the layout helper so
  they pass for both default and custom-prefix builds.
