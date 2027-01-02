# Agent notes

How to work in this repo, and the rules that must not be broken by accident.
The behavior contract is `openspec/specs/`; the user manual is `README.md`;
open changes and unimplemented specs are `openspec/changes/`; historical
rationale (`Dn` records) is in
`openspec/changes/archive/0000-baseline/decisions.md`. New design decisions and
rejected alternatives go in the change's `design.md`.

## OpenSpec workflow

- Before changing behavior, read `openspec/specs/skybox/spec.md` and the
  relevant invariants below.
- Use an OpenSpec change under `openspec/changes/` (`proposal.md`, delta
  `specs/`, `design.md`, and `tasks.md`) only when behavior changes in a way
  that needs a spec delta: new or changed externally observable behavior,
  changed security/structural invariants, or a design with rejected
  alternatives worth recording. The workflow skills live in `.agents/skills/`.
- Skip OpenSpec for docs or typos, dependency or packaging-only maintenance,
  behavior-preserving refactors, and small bugfixes that restore behavior
  already in `openspec/specs/`. Small changes go straight to a fix/feat commit,
  with a test when applicable.
- OpenSpec is pinned in `mise.toml`. Validate with
  `mise exec -- openspec validate --all --strict` (or `openspec` directly when
  mise is active). Archive a change only after its tasks are ticked.
- Externally observable behavior belongs in the specs. Structural and security
  invariants stay in code, tests, and this file.

## Before changing the sandbox

Read `openspec/changes/archive/0000-baseline/decisions.md` and
`openspec/changes/containerized-skybox/design.md` before touching
`crates/skybox-cli`, `crates/skybox-bridge`, `crates/skybox-mcp`,
`crates/skybox-policy`, `packaging/PKGBUILD`,
`packaging/opencode-skybox.install`, or `packaging/images/`.
The containerized change supersedes D1/D3/D5/D13 and narrows D6/D12/D16/D19/D20/D23;
its design records the accepted `keep-id` fail-open trade-off and why option C
(`--uidmap` + `:idmap`) is deferred. D2 (no W^X denial), the VM rules, the
fixed capability verbs, the egress crate split, and the version source remain
load-bearing.

The old OS-user/coding-root/service/sidecar/tmpfiles machinery is **retired**;
do not reintroduce it. Legacy `/var/lib/opencode-agent` data is preserved by
packaging and migrated/cleaned only manually.

## Invariants

One line each; the ID is where the reasoning is (historical `Dn` IDs refer to
`openspec/changes/archive/0000-baseline/decisions.md` unless the containerized
change's design says otherwise).

- The boundary is rootless Podman namespaces + explicit bind mounts + the
  human-owned bridge, **not** systemd/OS-user hardening. Generate the mount list
  in one place and never add host home, SSH, credential, host `/usr` or prefix
  directories, or toolchain mounts. The sole host system-prefix mount is the
  validated single read-only `skybox-mcp` executable file at
  `/usr/local/bin/skybox-mcp` (`/usr/bin/skybox-mcp` under the default `/usr`
  prefix, otherwise `$prefix/bin/skybox-mcp` from the compiled `SKYBOX_PREFIX`).
  The only VM SSH files inside a session are the explicit per-session staged
  copy under its runtime directory (`/run/skybox/vm`), never the host VM SSH
  tree or host `~/.ssh`. → D1 superseded
- Run rootless Podman only: one persistent container per session with
  `--userns=keep-id:uid=1000,gid=1000`, `--cap-drop=all`,
  `--security-opt=no-new-privileges`, `--pids-limit=2048`, and a private tmpfs
  `/tmp`; never add `--uidmap`/`:idmap`, rootful Podman, or Docker. → D1 superseded,
  option C deferred
- `keep-id` is deliberately fail-open: container non-root uid/gid 1000 maps to
  the invoking user, container root maps to a subuid, and a mistaken host mount
  or container escape runs as the invoking user. Containers are not a
  hypervisor boundary; use disposable `vm/` guests for untrusted code.
  → D1 superseded
- `MemoryDenyWriteExecute`/W^X denial stays off. Don't re-add it "for
  hardening"; it is not the boundary and it breaks V8/WASM, `hk` and `gdb`. → D2
- Project and session data are mounted at their identical canonical absolute
  host paths: project at `$project:$project`; session data at
  `$session-dir:$session-dir` (`$XDG_DATA_HOME/skybox/sessions/<session-id>/`)
  containing `home/` (`$HOME`, histories, caches, user-local installs) and
  `worktrees/`. No synthetic `/workspace`, coding root, root-owned mount
  targets, or basename target hashing. → D3/D5/D13 superseded
- Session identity is `<sanitized-basename>-<sha256(canonical realpath)[:12]>`;
  one persistent logical session per canonical project directory; container name
  `skybox-<session-id>`; labels `skybox.managed=true`, `skybox.session`,
  `skybox.image`, `skybox.image_ref`, `skybox.config`, `skybox.project`;
  stopped/killed/removed containers preserve state and are
  started/reused/recreated (including when the effective image tag or mount/env
  configuration changes); deletion is explicit only, with no automatic GC. → D19
  narrowed
- `skybox` refuses to export protected host paths (root, `$HOME`, system
  directories, ancestors of the home/XDG roots, or paths inside the skybox
  data/state/config/runtime trees), so the container mount list cannot be
  widened into host home, credentials, toolchains, or host-only state by
  running in the wrong directory.
- The shared agent layer is `$XDG_DATA_HOME/skybox/agent/`:
  `config/opencode/` (mounted read-only at `<session-home>/.config/opencode`,
  including global `AGENTS.md`; edit on the host) and `opencode/auth.json`
  (writable at `<session-home>/.local/share/opencode/auth.json`); histories/
  caches/user-local installs stay per-session and project `AGENTS.md` stays in
  the project tree. Only the in-container OpenCode server reads this layer; the
  host TUI is a thin `--server` client and must not use it for execution.
- Host-only session state is `$XDG_STATE_HOME/skybox/sessions/<session-id>/`
  (`record.json`, `server.json`, `server.env`, `origins/<export-name>`,
  `audit.log`, `bridge.log`, `bridge.pid`) and must never be mounted, not even a
  parent directory. Only the runtime directory is exposed, mounted read-only at
  `/run/skybox`; it contains the bridge socket and the session's explicit staged
  `vm/` SSH snapshot (the sole host VM SSH files visible in a session, never the
  host VM SSH tree or human `~/.ssh`).
- Each persistent session runs one explicit in-container OpenCode server
  (`opencode serve --hostname 0.0.0.0 --port 4096`) with mode-0600 host-only
  `server.json`/`server.env` endpoint/password state; the password never enters
  `record.json`, labels, mounts, or podman argv (`--env-file` for the server
  exec, child env for the host client). Persistent containers publish exactly
  one loopback-only `--publish 127.0.0.1:<host-port>:4096`; one-off containers
  publish none. Readiness uses the in-container OpenCode CLI and OpenCode's
  background-service `service.json` is never used or made writable.
- Human-owned capability provenance and grants live in
  `$XDG_STATE_HOME/skybox/{push,pr,allow}/` (`0700` directories, `0600` files;
  the `skybox-state` crate validates keys, uses `O_NOFOLLOW`, atomic writes, and
  a per-branch push lock); they are never mounted and are repository/PR-scoped,
  surviving `skybox session delete`. They record bridge-pushed commits, PRs the
  bridge opened, and explicit `skybox allow-pr` grants; they must never live in
  `.git` or another agent-writable path.
- `record.json` (version, session_id, projects, exports [{name,path,source}],
  image_override, container_name, bridge) is the launcher's authoritative
  exported-project allowlist and session metadata; the bridge re-reads it from
  the host-only state directory on every call and refuses missing/corrupt
  records instead of falling back.
- Capability calls go through `skybox-bridge` only: fixed validated verbs
  (`open_pr`, `edit_pr`, `list_issues`, `get_issue`, `create_issue`), argv-only
  and no shell, allowlist = recorded canonical exported project(s)
  (subdirectories accepted; outside paths, symlink escapes and session worktrees
  refused with a hint naming the exported project), and the `remote.origin.url`
  host snapshot in `origins/<export-name>` taken at launch and checked against
  git config on every call. `open_pr` updates only branches whose remote head is
  the commit the bridge last pushed or an open PR granted with
  `skybox allow-pr` (non-force; granted branches stay non-bridge-owned so
  revocation stops pushes); `edit_pr` edits metadata only for a recorded or
  granted open same-repository PR. The remote default branch comes from
  `git ls-remote --symref <recorded-remote> HEAD`, never the export's
  `origin/HEAD`. Never add `gh_api`/`git(args)` or a shell; PR base behavior
  unchanged. → D12 narrowed, D21/D22, D24
- `skybox --bridge` is opt-in; one bridge/socket per session, persistent until
  `skybox unmount`/`skybox session delete`; only the bridge socket is exposed
  from the bridge (the runtime dir may separately hold the explicit staged
  `vm/` snapshot when VMs are used); the bridge validates socket/state dirs and
  uses the host-only PID/state files. The bridge `--state-dir` is the
  per-session state; `--provenance-dir` is the separate capability state root
  (`$XDG_STATE_HOME/skybox`). Under `keep-id`, `SO_PEERCRED` same-uid is an
  accepted limitation (not a distinct-uid check); policy remains in the bridge
  and revocation is unmount/delete/record removal or
  `skybox allow-pr --remove`. → D12 narrowed
- The MCP surface exposes `skybox://exports` read-only from the launcher's
  `SKYBOX_EXPORTS` descriptor, listing the session's exported project(s) and
  not worktrees; it needs no bridge or credential and must never become a tool
  or write path. → D12/D20 adapted
- `skybox` requires host `opencode` and opens the chat as a host child
  (`opencode --server http://127.0.0.1:<host-port>` with `OPENCODE_PASSWORD` in
  child env) attached to the managed in-container server; it stays the
  foreground process-group leader with host cwd for terminal cwd tracking,
  forwards no OpenCode flags and rejects them with the `skybox opencode` hint;
  `--unmount` is refused with the `skybox unmount [project]` hint. Missing host
  `opencode` refuses before image prep/state changes. `skybox serve [--bridge]
  [--image <name>]` ensures the server and prints endpoint/password without
  launching the TUI. → D16/D23 narrowed
- `skybox opencode <args>` is the explicit agent-side CLI (no host `opencode`,
  no `sudo`, no session record change): inside the session's matching running
  container via `podman exec --interactive [--tty] --workdir <path>` (or
  otherwise a one-off container with a known project's session
  home/project/session/runtime mounts and exports descriptor or, outside a
  known project, only shared config/auth mounts with `HOME=/home/agent`).
  Server-backed commands receive `--standalone` (except `service`/`serve` and
  explicit `--server`/`--standalone`) so a fresh read-only shared config never
  writes `service.json`.
- `skybox list` reports known sessions (project, session id, image, state);
  `skybox unmount [project|id]` removes container+bridge+server endpoint state
  and keeps session data/state; `skybox session delete [project|id]` removes
  container+bridge+data/state/runtime without touching the project tree or other
  sessions; targets resolve cwd/subdirectory/id/project path/unambiguous basename;
  unknown/ambiguous targets refuse non-zero without changes.
- Images are resolved from `$XDG_CONFIG_HOME/skybox/config.json` (`default_image`,
  `projects`, `images`) plus strict directory discovery under
  `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile` (directory is context;
  duplicate/conflicting or stray entries refused); validate before state
  changes; precedence is session override (`--image`, stored in the record and
  preserved across launches and recreations) > component-wise longest project
  path prefix > default. Local Containerfile images always invoke `podman build`
  (Podman layer cache detects definition/context/base changes) and their image
  ID participates in container recreation, while prebuilt images are pulled
  only when absent. A leading `# skybox-base: <profile>` comment selects a
  shipped base profile (`arch-1`), prepared first and injected as
  `SKYBOX_BASE` via `ARG SKYBOX_BASE`/`FROM ${SKYBOX_BASE}`; no directive means
  standalone. Base profiles carry the invariant agent user/mount-target
  scaffolding and OpenCode; the built-in `default` extends `arch-1` with
  `github-cli`/`ripgrep`. `skybox-mcp` is not baked into base/default/user
  images or required in user Containerfile contexts: the launcher validates the
  statically linked host `skybox-mcp` executable (installed under the compiled
  install prefix, `/usr/bin/skybox-mcp` by default; `SKYBOX_MCP` dev/test
  override) and mounts it read-only at `/usr/local/bin/skybox-mcp` in every
  persistent and one-off container. Local tags are
  `localhost/skybox/<name>:<version>` and
  `localhost/skybox-base/<profile>:<version>` (`2.2.0` in this release); no
  baked credentials; failures refuse before project/session state changes.
- No host toolchain mounts and no runtime system package installation (non-root,
  capabilities dropped); toolchains belong in images and user-local installs in
  session `home/` persist across container removal/recreation. The single-file
  read-only `skybox-mcp` shim mount is launcher plumbing, not a host toolchain.
- Remote egress lives only in `skybox-egress`, and only `skybox-bridge` may
  depend on it. `skybox` (the CLI) may run local host commands (`podman`, `git`,
  etc.) but must not depend on the egress crate or an HTTP/TLS stack;
  `skybox-mcp`, `skybox-policy`, and the filesystem-only `skybox-state` stay
  free of egress, and `skybox-mcp`/`skybox-policy`/`skybox-state` stay free of
  `Command`/network I/O (`skybox-mcp` must not link `skybox-state`). → D14
- The product version lives in the root `Cargo.toml`; `packaging/PKGBUILD`
  derives `pkgver` from it and owns only `pkgrel`, and `flake.nix`/`nix/` are
  the NixOS packaging (also deriving the version from `Cargo.toml`, never
  duplicating it). The Arch package depends on host `opencode` and the Nix
  wrapper includes `opencode` in `PATH` for the required host TUI client. The
  package installs
  base-profile and default image definitions under
  `$prefix/share/skybox/images/{bases/<profile>,default}/` and
  `$prefix/bin/skybox-mcp` as a static executable (`/usr` is the default
  compiled prefix and the Arch package layout; the Nix package compiles the
  store path as `SKYBOX_PREFIX` into regular files, including x86_64-only
  `skybox-vm`, with no wrapper `SKYBOX_*` path overrides; the NixOS module adds
  only packages plus `virtualisation.podman.enable` and never creates services,
  accounts, or groups); its `.install` cleanup removes old
  service/account/group/password/sidecar scaffolding on upgrade without deleting
  legacy `/var/lib/opencode-agent` (manual migration/cleanup instructions
  printed only while that directory exists) and keeps VM data around on
  removal. → D17, D6 adapted
- Each `vm/` guest is a disposable test box, **not** the skybox boundary: no host
  mounts, no host credentials, one key per run, and `skybox vm up`/`down` stay
  human-run (the sandbox has no `/dev/kvm`). Runs are independent — own key,
  `known_hosts` and `Host vm-<id>` alias; `Host vm` is only the newest; `skybox
  vm …` dispatch to `skybox-vm` is unchanged. The session container is the SSH
  client: `skybox vm up`/`down` stage a per-session snapshot under that
  session's runtime `vm/` directory and refresh existing sessions, the session
  home includes `/run/skybox/vm/config`, and session containers map only the
  configured VM loopback port range with rootless pasta `-T`; the host
  `~/.ssh/config` is never written and the guest port stays on host loopback.
  → D8, D15, D18 adapted
- The libvirt domain keeps a `<video>` device. libvirt launches with
  `-nodefaults`, so without it there is no VGA BIOS and GRUB's
  `gfxpayload=keep` triple-faults the guest right after `Booting`. → D11

## CLI and state conventions

- `skybox-state` has one generic record traversal and removal path
  (`State::list_kind` / `State::remove_record` in
  `crates/skybox-state/src/listing.rs`) behind per-kind `list_*` / `remove_*`
  wrappers; record types/validators live in `record.rs` and hardened file I/O
  in `store.rs`. Never copy the state walk for a new kind.
- Listing is read-only and must not create `$XDG_STATE_HOME/skybox`: CLI
  listings open via `cli_state::open_optional` (`State::open`, missing
  directory means empty); writes/removals use `cli_state::open_or_create`.
  Corrupt or invalid records are errors, never silently treated as
  empty/absent. `list_*` returns `io::Result<Vec<_>>`; `remove_*` returns
  `io::Result<bool>` (`true` removed, `false` absent), and callers report the
  bool accurately instead of claiming removal when nothing was removed.
- `skybox-cli` capability commands share `args.rs` (`parse_mode` /
  `parse_number`), `target.rs` (`resolve_target` / `RemoteTarget` /
  `TargetError` for project/session → recorded remote), `revoke.rs` (explicit
  target, current session, unique cross-repo fallback, ambiguity refusal,
  accurate removal reporting), and `cli_state.rs`. Reuse these and
  `skybox_state::valid_branch` (the single safe branch alphabet; no leading
  `-`) rather than cloning `grants.rs` or duplicating validation.
- Branch on typed error variants (`FindSessionError::{NoSession, Other}`,
  `TargetError::{NoSession, Other}`), never on `Display`/error text. Every
  stderr line carries the `skybox: ` prefix exactly once; `RevokeSpec.hint` is
  a bare `skybox ... <project>` command printed after a single
  `skybox: name the project:` prefix. Tests must assert exact
  error/ambiguity wording (see the `ambiguous_remove_*` tests).
- CLI unit tests inject `Paths` via `test_support` fixtures and typed
  `*_with_paths` helpers, never env-driven command entry points, so tests
  cannot read or create the real `$XDG_STATE_HOME`.

## Versioning & releases

The root `Cargo.toml`'s `[workspace.package].version` is the single product
version (D17); `packaging/PKGBUILD` derives `pkgver` from it, `flake.nix`/`nix/`
derive the Nix package version from it without duplication, and `pkgrel` is the
Arch-only package revision. Nix packaging uses the compiled store `SKYBOX_PREFIX`
layout (regular files, static `skybox-mcp`, x86_64-only `skybox-vm`) and its
NixOS module must not add system services, accounts, or groups.

- **PRs do not bump versions.** Use conventional commit subjects (`feat:`,
  `fix:`, `feat!:`) and leave `[workspace.package].version` and `pkgrel`
  untouched. After merges land on `main`, `mise run release` runs `cog bump
  --auto --annotated 'Release v{{ version }}'` (configured in `cog.toml`): it
  derives the next SemVer version from commits since the last `vX.Y.Z` tag,
  updates `Cargo.toml` and `Cargo.lock`, commits the bump, and creates the
  annotated `vX.Y.Z` tag. Push the commit and tag with `git push --follow-tags`.
  Tags are unsigned — unfortunately cocogitto 7.0.0 cannot sign tags. The commit
  message is the release note.
- **Packaging stays manual.** The version bump does not touch
  `packaging/PKGBUILD`; reset `pkgrel` to 1 for a new product version and
  refresh `sha256sums` by hand. A **packaging-only change** (dependencies,
  build/install hooks, checksum refresh, or an implementation-only rewrite)
  bumps `pkgrel` via `./scripts/packaging` or manually. The Rust workspace is
  copied in `prepare()` and is not in `source=()`; edits to the `.install` hook
  or built-in image definitions under `packaging/images/` (including the
  `packaging/Containerfile{,.base-arch-1}` symlinks) still need a revision,
  edits to files in `source=()` (such as the built-in `Containerfile`s) also
  invalidate `sha256sums`, and any change to shipped code needs a revision —
  never re-cut an existing `pkgrel` silently.
- **Docs change nothing.** `README.md`, `AGENTS.md`, `openspec/` and `.agents/`
  are not in `source=()`, so a commit touching only them needs no revision at
  all.

## Where things go

Each path has one job. Adding a second kind of content is what makes docs rot.

| Path | Job | Changes by |
|---|---|---|
| `README.md` | user manual: what it does, how to use it, what it guarantees | rewriting |
| `AGENTS.md` | how to work here: conventions, invariants | adding one-line rules |
| `openspec/config.yaml` | planning context and artifact rules | editing |
| `openspec/specs/` | current behavior contract (requirements and scenarios) | syncing/archiving changes |
| `openspec/changes/<id>/` | proposal, delta specs, design, and tasks for work in flight | editing, then archiving |
| `openspec/changes/archive/` | completed changes and the baseline decision/architecture history | archiving |
| `packaging/` | Arch package metadata, install cleanup hook, and built-in image definitions | editing with packaging/release updates |
| `flake.nix`, `nix/` | Nix flake package and NixOS module for the same binaries and image definitions | editing with packaging/release updates |
| `lints/`, `sgconfig.yml` | ast-grep last-line-of-defense syntactic convention rules | editing YAML rules with the lint policy |

Open questions and in-flight work are open changes under `openspec/changes/`
(for example `acceptance-pass`, `github-pr-access`) until decided. A decided
change archives and its design keeps the rejected alternatives; git history is
the archive for superseded scratch notes.

## Shell

The maintainer's shell is **nushell**. Commands written into docs or handed over
must be valid `nu`: no `\` line continuations, no `&&`/`||` (use `;` and
`try { } catch { }`), and `$env.NAME` for environment variables. Put shell
examples in ` ```nu ` blocks and parse-check them (for example
`nu --ide-check 100 <file>` and ensure no error diagnostics) before committing.

## Lint policy

Enforcement is layered; stronger layers always come first:

1. **Rust types, visibility and compile-time structure.** Make illegal states
   unrepresentable with newtypes, module boundaries, exhaustive matching, and
   `#[cfg(not(test))]` gates. Behavior and error/ambiguity wording belong in
   Rust unit tests (no shell-script `grep` tests for code shape or text).
2. **Compiler and Clippy lints.** `mise run lint` runs formatting and
   `-D warnings` Clippy for the workspace and the standalone `vm/` crate, plus
   ast-grep. `skybox-cli` denies `clippy::print_stderr` crate-wide, so stderr
   diagnostics must go through `output::error!`, the single owner of the
   `skybox: ` prefix.
3. **ast-grep is only the last line of defense.** Rules under `lints/ast-grep/`
   (configured by root `sgconfig.yml`) guard residual syntactic conventions
   stable Rust cannot express. Never use ast-grep as a substitute for a
   type-enforced or compile-checked boundary or a Rust unit test, and do not add
   grep/shell tests for conventions.

Concrete mechanisms now in place:

- `revoke::Hint::command` adds the `skybox` program name itself and rejects an
  empty command, a repeated `skybox` name, or embedded newlines; `output::error!`
  / `output::format_error` owns the `skybox: ` stderr prefix once across
  diagnostics and progress/spinner lines. Only raw replay of captured
  external-command output is exempt because it is not a `skybox` diagnostic.
- Env-driven entry points (`Paths::from_env`, `load_paths`, command entrypoints)
  are `#[cfg(not(test))]`, so unit tests inject `Paths` through
  `test_support`, `Paths::from_lookup`, or `*_with_paths` helpers.
- State directory traversal stays behind `State` methods (`State::kind_dir` lives
  in `store.rs`); raw walking (`RawDir`, `open_child_dir`, `list_names`,
  `remove_file`) is confined to `skybox-state`'s `store.rs` and `listing.rs`.
- ast-grep rules guard those boundaries against regression: state traversal
  escalation (including qualified call paths), duplicate shared CLI helpers
  (`parse_mode`/`parse_number`, `resolve_target`, `revoke`/`ambiguity_message`),
  branch predicate ownership (`valid_branch`, `branch_name_is_safe`),
  error-Display prose matching in non-test code, and duplicated
  `skybox: skybox` prefixes in non-test CLI strings. Inline `#[cfg(test)]`
  modules are exempt where tests must assert diagnostics.

Run `mise run lint` for the full check, or `mise exec -- ast-grep scan` for the
rules alone.
