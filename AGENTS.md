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
- Behavior changes go through an OpenSpec change under `openspec/changes/`:
  `proposal.md`, delta `specs/`, `design.md`, and `tasks.md`. The workflow
  skills live in `.agents/skills/`.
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
  in one place and never add host home, SSH, credential, `/usr` directory, or
  toolchain mounts. The sole host `/usr` mount is the validated single
  read-only `/usr/bin/skybox-mcp` file at `/usr/local/bin/skybox-mcp`. → D1
  superseded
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
- The shared agent layer is `$XDG_DATA_HOME/skybox/agent/` per selected
  harness: OpenCode keeps `config/opencode/` (writable at
  `<session-home>/.config/opencode`), `opencode/auth.json` (writable at
  `<session-home>/.local/share/opencode/auth.json`), and
  `config/opencode/AGENTS.md` (read-only at
  `<session-home>/.config/opencode/AGENTS.md`); pi has `pi/` (writable at
  `<session-home>/.pi/agent`) with bootstrap `mcp.json`, `auth.json`, and
  read-only `AGENTS.md` at `<session-home>/.pi/agent/AGENTS.md`. Pi sessions
  use per-session `PI_CODING_AGENT_SESSION_DIR`; histories/caches/user-local
  installs stay per-session and project `AGENTS.md` stays in the project tree.
  A new built-in harness is one descriptor in `harness.rs`, not scattered
  OpenCode branches.
- Host-only session state is `$XDG_STATE_HOME/skybox/sessions/<session-id>/`
  (`record.json`, `origins/<export-name>`, `audit.log`, `bridge.log`,
  `bridge.pid`) and must never be mounted, not even a parent directory. Only the
  runtime directory's `bridge.sock` is exposed, mounted read-only at
  `/run/skybox`.
- `record.json` (version, session_id, projects, exports [{name,path,source}],
  image_override, harness_override, container_name, bridge) is the launcher's
  authoritative exported-project allowlist and session metadata; the bridge
  re-reads it from the host-only state directory on every call and refuses
  missing/corrupt records instead of falling back. Effective harness is
  session `harness_override` (`--harness`) > configured `default_harness` >
  `opencode`; missing/null `harness_override` keeps legacy records on
  OpenCode; validate before preflight/image/state changes.
- Capability calls go through `skybox-bridge` only: fixed validated verbs
  (`open_pr`, `list_issues`, `get_issue`, `create_issue`), argv-only and no
  shell, allowlist = recorded canonical exported project(s) (subdirectories
  accepted; outside paths, symlink escapes and session worktrees refused with a
  hint naming the exported project), and the `remote.origin.url` host snapshot
  in `origins/<export-name>` taken at launch and checked against git config on
  every call. Never add `gh_api`/`git(args)` or a shell; PR base behavior
  unchanged. → D12 narrowed, D21/D22
- `skybox --bridge` is opt-in; one bridge/socket per session, persistent until
  `skybox unmount`/`skybox session delete`; only the socket is exposed; the
  bridge validates socket/state dirs and uses the host-only PID/state files.
  Under `keep-id`, `SO_PEERCRED` same-uid is an accepted limitation (not a
  distinct-uid check); policy remains in the bridge and revocation is
  unmount/delete/record removal. → D12 narrowed
- The MCP surface exposes `skybox://exports` read-only from the launcher's
  `SKYBOX_EXPORTS` descriptor, listing the session's exported project(s) and
  not worktrees; it needs no bridge or credential and must never become a tool
  or write path. → D12/D20 adapted
- `skybox` opens the selected harness chat as a child
  (`podman exec -it <container> <harness-binary>`) so it stays the foreground
  process-group leader with host cwd for terminal cwd tracking; it forwards no
  harness flags and rejects them with the `skybox agent <harness>` hint;
  `--unmount` is refused with the `skybox unmount [project]` hint. → D16/D23
  narrowed
- `skybox agent <harness> <args>` is the explicit agent-side CLI (no host
  harness binary, no `sudo`, no session record change); `skybox opencode ...`
  stays a compatibility alias for `skybox agent opencode ...`. It runs inside
  a running session container only when that container's `skybox.harness`
  label matches the requested harness, otherwise a one-off container with a
  known project's session home/project/session/runtime mounts and exports
  descriptor (or outside a known project, only shared config/auth/global
  `AGENTS.md` mounts with `HOME=/home/agent`). Unsupported image binaries fail
  with a diagnostic naming the harness binary and suggesting its built-in
  image; never fall back to a host binary.
- `skybox list` reports known sessions (project, session id, image, effective
  harness, state);
  `skybox unmount [project|id]` removes container+bridge and keeps state;
  `skybox session delete [project|id]` removes container+bridge+data/state/runtime
  without touching the project tree or other sessions; targets resolve
  cwd/subdirectory/id/project path/unambiguous basename; unknown/ambiguous
  targets refuse non-zero without changes.
- Images are resolved from `$XDG_CONFIG_HOME/skybox/config.json` (`default_image`,
  `default_harness`, `projects`, `images`); validate before state changes;
  image precedence is session override (`--image`, stored in the record and
  preserved across launches and recreations) > component-wise longest project
  path prefix > default. Harness selection is independent of image selection.
  Built-in images are `default` (OpenCode, Arch + git/ssh/gh/ripgrep) and
  `pi` (Arch + Node/npm + pinned `@mariozechner/pi-coding-agent`, binary `pi`);
  both use local tag `localhost/skybox/<name>:<version>` (`2.2.0` in this
  release) and are built from installed
  `/usr/share/skybox/images/<name>/Containerfile`. `skybox-mcp` is not baked
  into images or required in user Containerfile contexts: the launcher
  validates the statically linked host `/usr/bin/skybox-mcp` (`SKYBOX_MCP`
  dev/test override) and mounts it read-only at `/usr/local/bin/skybox-mcp` in
  every persistent and one-off container. A selected image must provide the
  selected harness binary; missing binaries fail with a diagnostic, never a
  host fallback. User prebuilt or Containerfile+context images are supported
  without including `skybox-mcp`; lazy build/pull failures refuse the session
  before project/session state changes; no baked credentials. Container
  fingerprint and label include the harness and its mounts/environment.
- No host toolchain mounts and no runtime system package installation (non-root,
  capabilities dropped); toolchains belong in images and user-local installs in
  session `home/` persist across container removal/recreation. The single-file
  read-only `skybox-mcp` shim mount is launcher plumbing, not a host toolchain.
- Remote egress lives only in `skybox-egress`, and only `skybox-bridge` may
  depend on it. `skybox` (the CLI) may run local host commands (`podman`, `git`,
  etc.) but must not depend on the egress crate or an HTTP/TLS stack;
  `skybox-mcp` and `skybox-policy` stay free of egress and `Command`/network I/O.
  → D14
- The product version lives in the root `Cargo.toml`; `packaging/PKGBUILD`
  derives `pkgver` from it and owns only `pkgrel`. The package installs built-in
  image definitions at `/usr/share/skybox/images/default/Containerfile` and
  `/usr/share/skybox/images/pi/Containerfile` (local `source=()` entries are
  flattened by basename, so pi is sourced through `packaging/Containerfile.pi`)
  and `/usr/bin/skybox-mcp` as a static executable; its `.install` cleanup removes
  old service/account/group/password/sidecar scaffolding on
  upgrade without deleting legacy `/var/lib/opencode-agent` (manual migration/
  cleanup instructions printed) and keeps VM data around on removal. → D17,
  D6 adapted
- Each `vm/` guest is a disposable test box, **not** the skybox boundary: no host
  mounts, no host credentials, one key per run, and `skybox vm up`/`down` stay
  human-run (the sandbox has no `/dev/kvm`). Runs are independent — own key,
  `known_hosts` and `Host vm-<id>` alias; `Host vm` is only the newest; `skybox
  vm …` dispatch to `skybox-vm` is unchanged. → D8, D15, D18
- The libvirt domain keeps a `<video>` device. libvirt launches with
  `-nodefaults`, so without it there is no VGA BIOS and GRUB's
  `gfxpayload=keep` triple-faults the guest right after `Booting`. → D11

## Versioning & releases

The root `Cargo.toml`'s `[workspace.package].version` is the single product
version (D17); `packaging/PKGBUILD` derives `pkgver` from it, and `pkgrel` is
the Arch-only package revision. The rule is Arch's:

- **A behavior change bumps the product version** — new features, fixes, changed
  defaults. Run `mise run release --pkgver X.Y.Z`, which updates `Cargo.toml`
  and `Cargo.lock` and resets `pkgrel` to 1.
- **A packaging-only change bumps `pkgrel`** — dependencies, build/install
  hooks, checksum refresh, or an implementation-only rewrite. Run
  `mise run release`. The Rust workspace is copied in `prepare()` and is not in
  `source=()`; edits to the `.install` hook or built-in image
  definitions under `packaging/images/` (including their
  `packaging/Containerfile*` symlinks) still need a revision, edits to files in
  `source=()` (such as the built-in `Containerfile` and `Containerfile.pi`)
  also invalidate `sha256sums`, and any change to shipped code needs a
  revision — never re-cut an existing `pkgrel` silently.
- **Docs change nothing.** `README.md`, `AGENTS.md`, `openspec/` and `.agents/`
  are not in `source=()`, so a commit touching only them needs no revision at
  all.

Committing and tagging stay manual; the commit message is the release note.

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
