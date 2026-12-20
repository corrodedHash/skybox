# Design

## Context

See `proposal.md` for motivation. Today `Config::load` reads
`$XDG_CONFIG_HOME/skybox/config.json`; `ImageDefinition::Containerfile` carries
absolute `containerfile` and `context` paths; `prepare_image` skips a local
build whenever `localhost/skybox/<name>:<version>` already exists, and the
built-in `default` context bundles the entire agent recipe plus the
`skybox-mcp` binary. Container `skybox.image_ref` labels only contain the tag
string, so an image rebuilt under the same tag would not trigger recreation.

## Goals / Non-Goals

**Goals:**

- One maintained place for the agent image invariants (OS, OpenCode, uid/gid
  1000, `/home/agent` mount targets), reusable by custom images. `skybox-mcp`
  stays a launcher-mounted runtime shim, not a baked image file.
- A self-contained Containerfile contract: standard `ARG SKYBOX_BASE` +
  `FROM ${SKYBOX_BASE}` selected by an explicit header comment.
- Convention-based image discovery under `$XDG_CONFIG_HOME/skybox/images/`
  with strict validation, coexisting with the existing `images` config map.
- Local builds always run through Podman so its layer cache detects definition,
  context, and base changes; recreate stale containers using resolved image
  identity.

**Non-Goals:**

- Additional base profiles (e.g. Debian) in this change; only `arch-1` ships.
- Declarative package lists or generated Dockerfiles.
- Skybox-maintained context hash/fingerprint cache; Podman owns cache keys.
- Prebuilt-image update checking/repulling while a reference exists locally.
- Changing image selection precedence or mount/container security flags.

## Decisions

### Built-in base profiles and layered images

- Reserve profile id `arch-1` with contract contents: Arch userland with
  ca-certificates, git, OpenSSH, shadow, OpenCode; agent user/group uid/gid
  1000; `/home/agent` home/config/auth/AGENTS placeholders. `skybox-mcp` is
  not copied into the profile context; the launcher keeps bind-mounting the
  static host binary at `/usr/local/bin/skybox-mcp` in every container.
- Ship its definition at `<images-dir>/bases/<profile>/Containerfile` with
  build context `<images-dir>/bases/<profile>/`. Local tag
  `localhost/skybox-base/<profile>:<version>` uses a distinct repository
  prefix from user/built-in images (`localhost/skybox/<name>`) so image names
  cannot collide.
- The base profile definition leaves build-time `USER root` (no trailing
  `USER`/`ENV`/`WORKDIR`/`CMD`) so derived Containerfiles install packages as
  root. The built-in `default` image extends `arch-1` and adds `github-cli`
  and `ripgrep`; it keeps trailing `USER agent`/`ENV HOME`/`WORKDIR`/`CMD` for
  manual use (the launcher passes its own runtime flags anyway).
- The built-in `default` Containerfile itself uses the same comment directive
  extension mechanism, so its build is base-arch-1 -> default.

### Containerfile base directive and option B

- Parse only the leading block of blank/comment lines in a Containerfile. A
  line whose comment body starts with `skybox-base:` declares the profile.
  Empty, unknown, or repeated declarations are errors. Directives after the
  first non-comment instruction are ignored as ordinary comments.
- A typed `BaseProfile` owns profile ids and validation. Planning reads each
  selected Containerfile once, resolves an optional `BaseProfilePlan`
  containing the validated profile, tag, Containerfile, and context, and
  verifies the base definition exists. Image definitions remain pure file and
  context references; preparation consumes the typed plan without re-parsing
  or re-validating.
- Preparation builds the profile image first (always invoking `podman build`)
  then runs `podman build --tag <user-tag> --build-arg
  SKYBOX_BASE=localhost/skybox-base/<profile>:<version> --file <file>
  <context>`.
- No directive means no base preparation and no `SKYBOX_BASE` build arg, so a
  standalone full Containerfile with its own `FROM` keeps working.
- Rejected: generated fragment concatenation (non-standard Containerfile, hides
  `FROM`), `ONBUILD` (cannot inject the base binary/context cleanly, obscures
  behavior), product-version-only base pinning (does not express package
  manager compatibility), heuristic detection of `pacman`/`apt` (fragile).
  Reopen option A only if standard Containerfile tooling cannot tolerate the
  two-line `ARG`/`FROM` pattern.

### Directory discovery and config coexistence

- New path `$XDG_CONFIG_HOME/skybox/images/<name>/`. Missing images directory
  means no discovered images. When present, every direct entry is strictly
  validated: must be a directory with a valid image name, not a built-in name,
  not already defined in `config.json`, and contain a readable regular
  `Containerfile`. Any stray file, invalid name, reserved name, or missing
  definition fails config loading before Podman or state changes.
- Discovered entries and config-defined Containerfile entries share one
  validation helper and map to `ImageDefinition::Containerfile { containerfile,
  context }`, reusing the execution path. Config `images` remains supported
  unchanged.
- Discovery runs before validating `default_image`/`projects` references, so
  config entries may reference discovered image names. Duplicate names between
  config and discovery are errors (no precedence).
- Rejected: per-image registration required in `config.json` (duplicates
  data), ignoring stray files (hides typos), config overriding discovery (two
  definitions for one name silently). Reopen if prebuilt images also need a
  convention; this change keeps prebuilt registration in `config.json`.

### Cache-aware builds and container recreation

- Local builds (built-in default, base profiles, user Containerfiles) always
  invoke `podman build`; remove the `image_exists` early return for that path.
  Podman's layer cache hashes instructions, copied context contents, and base
  image identity, so unchanged builds reuse layers and changed context/profile
  invalidates from that step. Prebuilt images retain `image exists` -> `pull`.
- Rejected: skybox-side context digest cache (duplicates Podman's ignore rules
  and hashing), relying on tag existence as today (ignores edits). Reopen a
  skybox-side fingerprint only if always-invoking build noticeably slows launch
  and Podman cannot expose a cheap no-op check.
- After build/pull, resolve `podman image inspect --format '{{.Id}}' <ref>`
  into one typed `PreparedImage { reference, id }` carried by `ContainerSpec`.
  Hash the reference and id into `spec_fingerprint` (existing `skybox.config`
  label) so a tag whose content changed recreates existing containers while
  preserving session state; no new container label or mount change is needed.
  `image inspect` failure is fatal before state changes.

## Risks / Trade-offs

- [Running `podman build` on every launch costs context hashing overhead] ->
  accepted per explicit user choice; Podman cache avoids network/package work
  and future profiling can add a fast-skip fingerprint if needed.
- [Containerfile package-manager commands remain OS-specific when a future
  profile changes distro] -> profile contract prevents silently feeding an
  incompatible base, and future releases can retain old profile definitions or
  fail early with a clear migration diagnostic.
- [Changing `skybox.config` fingerprint to include image id recreates running
  containers after rebuilds] -> intended, aligns with existing recreation path
  and preserves session state.
- [Packaging source basename collisions for two `Containerfile` files] ->
  use distinct `Containerfile.base-arch-1` symlink/source basename extracted
  alongside the existing `Containerfile` and install to the new tree.
- [Strict discovery may reject a stray file in the images directory] ->
  intentional per selected policy; error names the offending path.
