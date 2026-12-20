# Design

## Context

Today's shipped skybox model (see `proposal.md` and the baseline decisions in
`openspec/changes/archive/0000-baseline/decisions.md`) is built around a
separate `opencode-agent` OS user, an `opencode-agent.service` unit,
`write-sidecar` plus `/run/opencode-agent/server.json`, a root-owned coding
root `/var/lib/opencode-agent/coding`, and one `sudo mount` per project with an
idmapped bind mount. The human's `skybox` process reads the sidecar, mounts the
project at a synthetic `coding/<name>` path, runs the host `opencode` TUI as a
child against `opencode serve`, and optionally starts `skybox-bridge` under the
human identity. `skybox-mcp` runs as the agent user and discovers bridges by
globbing the coding-root `.bridges/<uid>/*.sock` directory; the bridge derives
its allowlist from the live mount table.

The containerized design changes three independent things at once, and they
need to be kept separate in the design:

1. **How the agent is isolated:** from an OS uid + idmapped mount to rootless
   Podman namespaces + explicit bind mounts + the human-owned capability
   bridge.
2. **Where the agent runs:** OpenCode and its MCP children move into the
   container, so the host `opencode serve`, sidecar, password file, and host
   TUI/server split retire.
3. **What persists where:** project and session state are mounted at identical
   absolute paths; per-session state and shared agent config live under the
   user's XDG directories; the container's writable layer is disposable.

Hard repository constraints still shape the implementation: the product is an
Arch package with a Rust workspace; `skybox-egress` is the only crate allowed
to name remote destinations and only `skybox-bridge` may depend on it (D14);
the capability manifest and fixed verbs stay as decided (D12/D21); the product
version stays in root `Cargo.toml` (D17); docs and commands use nushell rules;
and the VM subsystem (D8/D11/D15/D18) must keep working unchanged.

## Goals / Non-Goals

**Goals:**

- Run OpenCode (TUI and its MCP children) inside one rootless Podman container
  per session with `--userns=keep-id`; map the non-root container agent user to
  the invoking host user; make container namespaces, explicit bind mounts, and
  the human-owned bridge the boundary.
- Mount the canonical project directory and the per-session state directory at
  their identical absolute host paths; use the session's `home/` as `$HOME`;
  keep worktrees, histories, caches, and user-local installs in session state;
  make container stop/kill/remove non-destructive.
- Provide persistent, deterministic per-project sessions in v1: returning to
  the same project reuses the same session and state; deletion is explicit.
- Keep a shared per-user agent config layer (provider auth, OpenCode config,
  MCP registration, global `AGENTS.md`) separate from per-session state.
- Ship built-in image definitions and support user image/Containerfile
  registration; select images per project tree with a per-session override; no
  host tooling mounts and no runtime system package installs.
- Keep `skybox-bridge` human-owned and `skybox-mcp` credential-free in the
  image; expose only the session bridge socket; derive the allowlist from the
  launcher's record of the session's exported project(s); snapshot the remote
  on the host; adapt `skybox://exports`.
- Retire the account/group/service/sidecar/tmpfiles/coding-root/`sudo mount`
  machinery and update packaging, migration, docs, and invariants.

**Non-Goals:**

- Multiple/named sessions in the same project folder and multi-project mounts
  (v2).
- VM broker/polkit integration; no VM behavior changes in this change.
- Container egress filtering or network policy.
- Session garbage collection, size quotas, or automatic cleanup.
- Option C (`--uidmap` onto a subuid + `:idmap` mounts) hardening upgrade.
- Host toolchain parity or mounting host `/usr`/tool directories into the
  container.
- Keeping a host-side `opencode serve`, sidecar, password rotation, or host
  TUI against a container server.

## Decisions

### 1. Runtime and boundary: rootless Podman with `keep-id` (option B)

Run one rootless Podman container per session with
`--userns=keep-id:uid=1000,gid=1000` (or the image's non-root agent user),
so the container's non-root user maps to the invoking host user and files it
creates in the project and session mounts are stored as that user. The
container's root (uid 0) maps to a subordinate uid, not the host user. Drop
all Linux capabilities, set `no-new-privileges`, use a private tmpfs `/tmp`
and a bounded PID limit. Do not mount the host home, host credentials, host
toolchains, or host `/usr`.

**Why:** `keep-id` preserves the two properties users rely on — the agent can
edit the project and creates files owned by the invoking user — without a
root daemon or per-project sudo. Rootless Podman needs no Docker group or root
service. Dropping D1's separate host uid is deliberate: the boundary becomes
container namespaces + explicit bind mounts + the human-owned bridge. A
mistaken host mount or a host-side escape therefore runs as the invoking user;
that limitation is recorded in the README security model and in the decision
record superseding D1.

**Alternatives considered:**

- **Option A1/A2 (stay on the OS user; sudoers or a root export helper).**
  Cheapest fix for the sudo prompt, but keeps the account, service, sidecar,
  coding root, idmap bookkeeping, and host-toolchain coupling. Rejected because
  it does not deliver reproducible images or remove the arcane machinery.
- **Option C: explicit `--uidmap` onto a subuid + `:idmap` on project and
  state mounts.** This is the faithful upgrade path that keeps a host-uid
  fail-safe boundary. It is deferred, not rejected forever: it needs kernel and
  Podman idmap support, idmap on every writable mount, and careful debugging
  when a mapping is wrong (the same class of failure as the old `EOVERFLOW`
  bug). Reopen if the threat model requires the agent not to run as the human
  outside the namespace.
- **Rootless default without `keep-id`.** Container root maps to the invoking
  user, making the agent effectively root inside the container and causing
  subuid-owned files in the project. Rejected.
- **Rootful Podman or Docker.** A root daemon or `docker` group is
  root-equivalent and contradicts the rootless goal. Rejected.

**Reopen if:** the threat model demands a distinct host uid (then implement
option C and revise the boundary spec), or rootless user namespaces become
unavailable/unsupported on the target host.

### 2. Agent topology: OpenCode TUI and MCP children in the container

OpenCode runs entirely inside the session container. The chat path is a host
`skybox` process that ensures the session container exists and then spawns the
in-container OpenCode TUI (`podman exec -it … opencode`) as a child and waits.
`skybox` keeps its own cwd in the host project directory and stays the
terminal's foreground process-group leader, preserving D23's new-window cwd
behavior on the host. No host `opencode serve`, port publish, password file,
sidecar, health check, or host TUI/server version skew remains.

The session container is a named, disposable, session-scoped container that
can stay running while the session is open. It is not authoritative state:
killing or removing it loses nothing. Running `skybox` again ensures/starts or
recreates it from the same session state; a second terminal in the same
project attaches to the same session container rather than creating another
session.

**Alternatives considered:**

- **Host TUI + containerized `opencode serve` (the sketch in option B of the
  idea note).** This would keep the client-side code mostly unchanged and let
  one server serve multiple clients, but it needs port publishing, a password
  source, health checks, and a host client/server version-skew policy, and it
  keeps the long-lived host-server split the brief retires. Rejected.
- **One long-lived shared container with N mounts.** Podman cannot add a
  volume to a running container, so project switching would require recreating
  the container and losing in-memory state; it also makes session/project
  identity and bridge allowlisting ambiguous. Rejected.
- **Ephemeral `podman run --rm` container per `skybox` invocation.** Simpler
  lifecycle, but leaves no session container for a second terminal to attach
  to, complicates a session-scoped bridge socket and `skybox unmount`'s
  "close the session" meaning, and still needs the same host session registry.
  Chosen against in favour of a named disposable session container; the state
  model is identical either way.
- **Keep host `opencode` as the client and version-pin it to the image.**
  Reintroduces version skew and host OpenCode installation; rejected.

**Reopen if:** OpenCode's in-container TUI cannot run acceptably under
`podman exec`/TTY forwarding, or a future OpenCode client/server API makes the
host-client split materially simpler without weakening the boundary.

### 3. Session identity, state layout, and path-identical mounts

**Session identity.** In v1 the session identity is deterministic from the
canonical project realpath: a readable slug plus a short hash, for example
`<basename>-<sha256(realpath)[:12]>`. Both a direct path and a symlinked or
relative spelling resolve to the same session. Different project directories
get different sessions; colliding basenames are separated by the hash. The v2
named/multiple-session model can extend this without changing v1's identity
rule for existing sessions.

**Paths.**

- Session data (mounted into the container at the identical absolute path):
  `$XDG_DATA_HOME/skybox/sessions/<session-id>/` (default
  `~/.local/share/skybox/sessions/<session-id>/`), containing:
  - `home/` — the container's `$HOME` (histories, caches, user-local installs);
  - `worktrees/` — git worktrees and agent scratch space.
- Shared agent config (mounted into every session at the paths OpenCode
  expects): `$XDG_DATA_HOME/skybox/agent/`.
- Host-only session/bridge state (never mounted into the container, not even
  a parent directory): `$XDG_STATE_HOME/skybox/sessions/<session-id>/`
  (default `~/.local/state/skybox/sessions/<session-id>/`), holding the
  launcher record (canonical project path(s), image override, container name),
  bridge origin snapshots, and audit log.
- Bridge runtime socket: a per-session runtime directory (under
  `$XDG_RUNTIME_DIR/skybox/sessions/<session-id>/` or equivalent) containing
  only the socket, exposed inside the container at a fixed path such as
  `/run/skybox/bridge.sock`; the bridge's state directory is never mounted.

The project is mounted as `$realpath:$realpath` and the session data as
`$session_dir:$session_dir`; there is no synthetic `/workspace`. The container
creates mount-target directories in its ephemeral rootfs for arbitrary host
paths, and sets `HOME=<session_dir>/home` and `PWD`/workdir to the project path.

**Why path-identical:** git worktrees store absolute paths in their `.git`
file and in the main repo's `.git/worktrees/<name>/gitdir`. Identical paths
mean a worktree created by the agent works on the host and after the container
is killed and recreated. It also removes basename-collision/hash target logic,
the coding root, and any host-side path translation. Worktrees live in the
session state tree, not the container writable layer, so they survive
container removal.

**Deletion and lifecycle:** stopping/killing/removing a container never
deletes session data. `skybox unmount [project]` stops/removes the session
container and its bridge; `skybox session delete [project|id]` explicitly
removes the session data and host-only record. There is no automatic GC in
v1.

**Alternatives considered:**

- **Fixed `/workspace` inside the container.** Breaks worktree absolute paths
  and host/container path compatibility, and would require path mapping for
  every project path in tool output. Rejected.
- **Keep session state in the container writable layer or a Podman named
  volume.** Lost or tied to a container lifecycle, not path-identical, and
  harder to inspect/delete from the host. Rejected.
- **Keep the coding-root layout or auto-GC old state.** The coding root
  retires with D3/D13; automatic deletion risks losing histories and worktrees
  (v1 requires explicit deletion only). Rejected.
- **Multiple sessions per project in v1.** Deferred to v2; one logical session
  per canonical project directory is the v1 baseline.

**Reopen if:** users need concurrent named sessions or multi-project mounts
(v2), or OpenCode gains a session store that requires a non-path-identical
location.

### 4. Shared agent configuration and global `AGENTS.md`

Keep `$XDG_DATA_HOME/skybox/agent/` as a shared per-user layer separate from
per-session state. It holds OpenCode configuration and MCP registration (for
example under `config/opencode/`, mounted over the container's
`$HOME/.config/opencode/`), legacy OpenCode V1 provider auth
(`opencode/auth.json`), the OpenCode V2 credential snapshot
(`opencode/credentials/credentials.json`), and a global `AGENTS.md` applied to
every session. The launcher mounts the shared config/auth paths into each
session at the paths OpenCode expects, while per-session histories, caches,
databases, and worktrees remain in the session `home/`/`worktrees/` tree.
Project `AGENTS.md` files stay in each project tree. `skybox opencode` edits
this shared layer; `skybox opencode` does not require a running session
container.

Prefer mounting the global `AGENTS.md` read-only into sessions so a session
cannot silently rewrite instructions for future projects; config and legacy
auth stay writable so MCP registration and V1 migration persist. The
implementation verifies the exact global instruction/auth paths against the
OpenCode version in the built-in image and keeps the layout documented.

OpenCode V2 (2.6.x in the built-in image) keeps provider credentials in its
per-session SQLite database (`$XDG_DATA_HOME/opencode/opencode.db`, table
`credential`), not in `auth.json`; `auth.json` is read only by a one-time
database migration. Sharing just the auth file therefore made a login appear to
vanish. The shared V2 snapshot is the JSON array printed by
`opencode auth export`, mounted read-only through its directory at
`<session-home>/.local/share/opencode/credentials`. The directory mount (not a
single-file mount) is deliberate: the launcher atomically replaces the
snapshot on the host, and a directory bind mount sees the replacement in
already-running containers, whereas a single-file bind mount stays pinned to
the old inode.

The launcher synchronizes credentials around invocations that can read or
change them: the `skybox` chat launch (before the TUI, after it exits) and
`skybox opencode auth login|logout|import|switch` (after success). When the
snapshot exists, the session database is reconciled to it first: session
credentials absent from or different from the snapshot are removed with
`opencode auth logout <integrationID> <credentialID>`, then missing snapshot
entries are imported with `opencode auth import <snapshot>`. This is needed
because `auth import` only adds missing ids and skips existing ones, so
import-only syncing would keep logged-out, switched, or refreshed credentials
stale in other sessions. After the chat TUI exits (even with a signal, since a
login may have completed first) or after a successful credential-changing
command, the session's `auth export` is written back to the snapshot atomically
(private `0600`, unique sibling temp file plus rename).

A missing snapshot means first use or upgrade from 2.0.0: the launcher leaves
existing per-session credentials alone and seeds the snapshot after the next
chat or credential-changing command. A present snapshot, including `[]`, is
authoritative, so logging out of the last account propagates instead of being
resurrected from another session. A corrupt snapshot produces a warning and is
not overwritten by an un-reconciled session. Synchronization failures are
best-effort warnings: the invocation still runs, but the launcher skips the
post-export so it cannot replace a good snapshot with un-reconciled state.

For a one-off `skybox opencode auth ...` container outside a known session, the
V2 database would otherwise live only in the disposable container. The
launcher creates a private scratch `~/.local/share/opencode` directory under
`$XDG_RUNTIME_DIR/skybox/auth-<pid>`, mounts it at
`/home/agent/.local/share/opencode`, and runs the pre-sync, command, and
post-export as separate argv-only `podman run --rm` invocations sharing that
mount; the directory is removed afterwards. A known session uses its session
home instead, so its database persists per session. No `sh -c` wrapper is used.

**Alternatives considered:**

- **Per-session config/credentials.** Forces repeated login/configuration and
  contradicts the brief's shared layer; rejected.
- **Mount the human's real `~/.config/opencode` or host home.** Exposes host
  home/credentials and lets containerized config affect host OpenCode
  unexpectedly; rejected.
- **Share the whole OpenCode data directory or database across sessions.**
  Mixes session histories and caches between projects, breaks the per-session
  state rule, and risks SQLite contention; rejected. Only the credential
  snapshot, config, legacy auth, and global instructions are shared.
- **Repurpose `auth.json` as the V2 store.** OpenCode V2 imports it only once
  per database and then uses SQLite; writing exported credentials there would
  not be read again; rejected.
- **Mount the snapshot as a single file.** Host-side atomic replacement leaves
  running containers bound to the old inode, so updates would not appear until
  container recreation; rejected in favour of a read-only directory mount.
- **Import-only additive sync.** `auth import` skips existing credential ids,
  so logouts, account switches, and refreshed values would not propagate;
  rejected in favour of logout-then-import reconciliation.
- **Wrap import/command/export in one `sh -c` one-off container.** Violates the
  argv-only/no-shell norm and complicates quoting; rejected in favour of
  separate invocations sharing a scratch data mount.
- **Put agent config in the project tree.** Leaks credentials into projects
  and shares them with VCS; rejected.

**Reopen if:** OpenCode introduces per-project config isolation, a supported
shared credential store, a different auth store/export format, or stops
accepting the exported array for `auth import`.

### 5. Images, tooling, and configuration

- **Built-in images:** ship a small built-in set of Containerfiles/definitions
  (exact contents/names are an implementation detail; at least a default image
  with OpenCode and `skybox-mcp`). The package installs the image definitions
  and any build context (`skybox-mcp`, config defaults) under `/usr/share`;
  the image build is lazy on first use (pull/build if the version-tagged local
  image is absent) because the PKGBUILD cannot pull/build images at install
  time (network, `arch=('any')`). Build failures refuse the session with a
  clear diagnostic and leave state/project untouched. Images must not bake in
  host credentials.
- **User images/config:** user configuration lives at
  `$XDG_CONFIG_HOME/skybox/config.json` (default `~/.config/skybox/config.json`)
  and can declare:
  - `default_image`: built-in default name;
  - `projects`: map of project-tree path prefix to image name (longest matching
    prefix wins, so a monorepo subtree can override its parent);
  - `images`: user image names mapped either to a prebuilt image reference or
    to a Containerfile plus build context.
- **Selection precedence:** per-session override (for example `skybox --image
  <name>`, recorded in the host-only session record and shown by `skybox
  list`) > project config > built-in default. Changing the effective image
  recreates the session container while preserving session state. Configuration
  and image definitions are validated before creating a container or altering
  state.
- **No host tooling mounts / no runtime system installs:** toolchains are baked
  into images; user-local installs and caches live in session `home/`. The
  non-root/capabilities-dropped container cannot install system packages at
  runtime. No host `/usr`, cargo, node, mise, or similar mounts.

**Alternatives considered:**

- **Build/pull images in the PKGBUILD or an install hook.** Breaks offline
  installs, `arch=('any')`, and rootless/per-user image storage; rejected
  (lazy build on first use).
- **Publish images to a registry.** Adds registry/release infrastructure not
  needed for v1; lazy local build from shipped definitions is self-contained
  after the base image is available. Reopen later if distribution demands it.
- **Mount host toolchains read-only.** Reintroduces host pollution and host
  version coupling, and widens the mount surface; rejected.
- **Systemd user quadlets for every project.** Quadlets model long-lived
  services; interactive per-project sessions and mount-set changes are simpler
  to create/manage directly with `podman`, and no user daemon/linger should be
  required. Rejected for v1 (daemon/linger may be revisited if someone wants
  persistent background sessions).

**Reopen if:** users need a shared registry/cached image distribution, image
set grows enough to need explicit management commands, or rootless Podman
storage/build behavior makes lazy builds impractical.

### 6. Capability bridge and MCP integration

Keep the human-owned `skybox-bridge` as the only holder of GitHub/SSH
authority and keep `skybox-mcp` credential-free in the container image. The
fixed verbs (`open_pr`, `list_issues`, `get_issue`, `create_issue`), argv-only
execution, branch/prefix/base validation, bounded issue arguments, JSON-RPC
wire protocol, and egress split (D14/D21/D22) stay.

**Session-scoped bridge:**

- One bridge/socket per session, opt-in via `skybox --bridge` as today. The
  bridge is started by the human launcher, listens on a session-scoped host
  socket, and is tied to the session container lifecycle (stopped/removed by
  `skybox unmount`/session deletion). Only the socket is exposed to the
  container, at a fixed container path such as `/run/skybox/bridge.sock`
  (dedicated runtime directory containing only the socket). The bridge state
  directory — origin snapshots and audit log — stays under the host-only state
  path and is never mounted.
- **Allowlist:** the human launcher records the session's exported project(s)
  (canonical project path(s); v1 one project) in host-only state. The bridge
  reads/revalidates that record on every call, resolves `repo` against the
  recorded exported project(s) (subdirectories accepted, paths outside and
  session worktrees refused with updated worktree guidance), and checks the
  recorded `remote.origin.url` snapshot. The snapshot is taken on the host at
  session launch, never from inside the container.
- **MCP shim:** `skybox-mcp` connects to the fixed session socket path
  (configured via container env/fixed default) instead of globbing
  `.bridges/*.sock` or reading the coding-root mount table. It still advertises
  the capability manifest and answers cleanly when no bridge is running.
- **`skybox://exports`:** served read-only from a session export descriptor
  supplied by the launcher (for example env or a read-only mounted metadata
  file), listing the session's exported project(s) with name, path visible in
  the container, and host source; it does not list session worktrees or add a
  write verb.
- **Accepted limitation:** under `--userns=keep-id` the container process has
  the invoking host uid, so `SO_PEERCRED` no longer distinguishes the
  sandboxed agent from the human's own processes. Policy still lives in the
  bridge (validated verbs, allowlist, remote snapshot) and the socket is
  exposed only to the intended session. Reopen if option C / a distinct host
  uid returns or a stronger peer authentication mechanism is added.

**Alternatives considered:**

- **Keep the mountinfo allowlist.** There is no host coding-root mount table
  anymore and the container sees the project at its own path; using mountinfo
  would be wrong. The launcher's host-only record replaces it (re-read every
  call so removing/updating a session record revokes immediately). Rejected.
- **Auto-start the bridge for every session.** Would give GitHub write
  authority without the human's explicit `skybox --bridge` choice; keeping it
  opt-in matches D12. Reopen if UX strongly favors a per-session opt-in stored
  in the session record instead of a per-launch flag.
- **Credential/token in the container.** Rejected by D12 (exfiltratable and
  broader authority).
- **Mount the whole bridge state directory or keep a per-user socket glob.**
  Mounting state exposes origin/audit state to the agent; a per-user glob
  makes project identity ambiguous across sessions. Rejected.
- **Root broker or VM broker for GitHub.** Deferred; no VM work in this
  change.

### 7. CLI and session lifecycle

- Plain `skybox` (with its own flags `--bridge`, `--image`, `--help`,
  `--version`) resolves/creates the project's session, prepares the image,
  starts/attaches the session container, optionally starts the bridge, and
  spawns the in-container TUI child. No OpenCode flags are forwarded implicitly;
  unknown arguments are rejected with the `skybox opencode` hint.
- `skybox opencode <args>` runs the agent-side OpenCode CLI in a container
  context (shared config/auth, appropriate session home if in a project; a
  one-off container if no session container is running) without `sudo` or
  requiring the chat session container/server.
- `skybox list` prints known sessions: project path, session identifier,
  effective image, and container state (running/stopped); it does not depend
  on a sidecar or mount table.
- `skybox unmount [project]` closes a session: stops/removes its container and
  bridge, preserves persistent state. It accepts cwd, a listed session
  identifier/project path, and refuses unknown/ambiguous targets. `--unmount`
  remains refused with the `skybox unmount [project]` hint.
- `skybox session delete [project|id]` explicitly stops/removes container and
  bridge and deletes session state and host-only session/bridge record; the
  project tree and other sessions are untouched.
- `skybox vm …` remains an `exec` dispatcher to `skybox-vm` on the host (D15),
  unchanged.

**Alternatives considered:** repurposing `unmount` as destructive deletion
(rejected: `unmount` historically detaches without deleting the project;
explicit `session delete` makes destruction unmistakable); dropping `unmount`
and adding only `stop`/`rm` (rejected: keeps a familiar close operation and
preserves the old `--unmount` refusal test); deleting state on container exit
(rejected: violates persistent state).

**Reopen if:** v2 named sessions need richer selectors (`skybox session
--name`) or an explicit image-management command becomes necessary.

### 8. Packaging, dependencies, and migration

- `packaging/PKGBUILD`: add `podman` to `depends`; drop host `opencode`/`curl`
  where no longer used by the launcher; keep `git` (bridge/git operations),
  optional `github-cli`/`openssh` (capabilities), and VM optdepends. Install
  built-in image definitions/context under `/usr/share/skybox/`; remove
  `opencode-agent.service`, `write-sidecar`, and `opencode-skybox.tmpfiles`
  from `source=()` and `package()`. Update `sha256sums` and product version per
  D17.
- `.install`: idempotent upgrade cleanup stops/disables the old
  `opencode-agent` service, removes `/etc/opencode-agent/password` (service
  scaffolding), deletes the `opencode-agent` system account without `-r` and
  the `agent-workspace` group only if empty; no system account/group/password
  is created for the containerized package. Preserve `/var/lib/opencode-agent`
  (legacy credentials/coding data) untouched and print manual migration/cleanup
  instructions; do not automatically delete user data. `pre_remove` keeps the
  existing VM warning and stops any old-service leftovers; session containers
  are user-scoped rootless containers managed by `skybox` (document cleanup).
- Preflight in `skybox`: verify rootless Podman, subuid/subgid ranges,
  `newuidmap`/`newgidmap`, and unprivileged user namespaces with actionable
  errors before attempting a build/run.
- Migration docs: how to copy legacy agent config/auth from
  `/var/lib/opencode-agent/home` into `$XDG_DATA_HOME/skybox/agent/` if
  desired, and how to remove legacy `/var/lib/opencode-agent` after recovery.
  No automatic per-user migration from a root package hook.

**Alternatives considered:** auto-copying legacy credentials in `.install`
(cannot safely know/choose per-user destinations, runs as root; rejected);
deleting legacy data on upgrade (violates D6's preserve-credentials principle;
rejected); registry-hosted images (deferred); keeping the old service around
alongside containers (confusing dual model; rejected).

## Risks / Trade-offs

- **Boundary fails open if a bad host mount is added** → Keep the container
  invocation's mount set generated and tested in one place (project,
  session state, shared config, read-only socket only), add source/argv
  regression tests that reject host home/SSH/credentials/tool directories, and
  document the accepted D1 supersession; option C remains the upgrade path.
- **Same host uid means `SO_PEERCRED` cannot distinguish agent from human** →
  Accept explicitly; keep policy in the human-owned bridge, expose only the
  session socket to the intended container, and revalidate verbs/allowlist/remote
  on every call.
- **Unprivileged user namespace/kernel escape lands as the human user** →
  Document threat model (containers are not a hypervisor boundary; use the
  disposable VM path for untrusted third-party code); no host credentials in
  the container; no host mounts beyond the allowlisted paths.
- **Rootless Podman/subuid setup friction** → Preflight checks with exact
  remediation (`/etc/subuid`, `/etc/subgid`, `newuidmap`/`newgidmap`,
  `podman system migrate`), docs in nushell syntax; package documents `podman`
  dependency.
- **Image build/pull maintenance and first-run latency** → Version-tag built-in
  images, lazy build once with caching, clear build-failure diagnostics, and
  document rebuild after upgrades; images contain no credentials.
- **Shared agent config is writable by the agent** → Keep global `AGENTS.md`
  read-only in sessions; config/auth must stay writable for login/MCP
  registration; host OpenCode never reads this layer as host config. Shared
  config remains an intentional agent-writable surface (same as today's agent
  home) and is not a host execution path.
- **Session state grows without v1 quotas/GC** → Explicit `skybox session
  delete` and documentation; quotas/GC deferred to v2.
- **Path-identical mounts expose host path layout and require mount targets**
  → Document that paths are visible as on the host; verify container runtime
  creates target directories in its writable rootfs and tests cover arbitrary
  nested/home-like paths.
- **Old `/var/lib/opencode-agent` data remains after upgrade** → Intentional
  preservation; install prints manual migration/cleanup instructions and docs
  name the path.
- **VM behavior could regress while the sandbox boundary changes** → Keep VM
  requirements and `skybox-vm` host-only/unchanged; include VM dispatch and
  human-run boundary checks in acceptance.

## Superseded / narrowed decisions

- **D1 superseded:** boundary is no longer the OS user + idmapped export; it
  is rootless Podman namespaces + explicit bind mounts + human-owned bridge.
  New decision record must document the accepted `keep-id` fail-open trade-off.
- **D3 superseded:** disk-backed coding root `/var/lib/opencode-agent/coding`
  and tmpfiles rule retire; session state lives under `$XDG_DATA_HOME/skybox/`.
- **D5 superseded:** basename collision/sha256 target naming retires with the
  coding root.
- **D13 superseded:** root-owned mount targets/coding root and `coding/worktrees`
  retirement; worktrees live in session state.
- **D19 narrowed:** `skybox list`/`unmount` survive as session commands
  (`--unmount` still refused); session deletion is explicit.
- **D12 narrowed:** human-owned bridge, fixed verbs, argv-only, and remote
  snapshot stand; allowlist becomes the launcher's session export record,
  only the session socket is mounted, one bridge per session, and
  `SO_PEERCRED` is not a distinct-uid check under `keep-id`.
- **D20 adapted:** `skybox://exports` lists session exported project(s);
  worktree guidance moves to session worktrees.
- **D6 adapted:** package removal no longer owns an agent home via the old
  package directory; legacy `/var/lib/opencode-agent` is preserved with
  instructions, and explicit session deletion is the data-destruction path.
- **D16/D23 narrowed:** `skybox opencode` runs in container context; the chat
  client remains a child so host cwd tracking stays on the host path.
- **D2 stands (re-expressed):** containers do not enable MDWE/W^X denial;
  V8/WASM, `hk`, etc. must keep working.
- **D8/D11/D15/D18 stand:** VM lifecycle unchanged.
- **D14/D17/D21/D22 stand:** egress crate split, version source, fixed issue
  verbs, and PR base behavior unchanged.

## Migration Plan

1. Implement the session model/container runtime and image/shared-config
   support behind the new `skybox` CLI; keep the old package's files until the
   new path is tested.
2. Update bridge/MCP/policy and tests; verify fixed verbs and egress checks.
3. Update packaging: remove old unit/sidecar/tmpfiles from `source=()` and
   `package()`, add image definitions and Podman dependency; make `.install`
   stop/disable/remove old service/account/group/password while preserving
   `/var/lib/opencode-agent`.
4. On upgrade (`pacman -U`), verify old service/account/group/sidecar are gone,
   legacy data remains, and the new package installs image definitions. A user
   copies legacy config/auth into `$XDG_DATA_HOME/skybox/agent/` if desired,
   then runs `skybox` to build the image and create the first session.
5. Rollback: the old `/var/lib/opencode-agent` data and old package can be
   reinstalled if needed; new per-session state under `$XDG_DATA_HOME/skybox/`
   is independent and can be removed explicitly. Document that containers and
   session state are not automatically migrated back.

## Open Questions

- **Exact built-in image set and names.** The approach requires at least a
  default image with OpenCode and `skybox-mcp`; the exact additional built-in
  images (for example Rust/Node toolchains) and their contents can be settled
  during implementation without changing the contract.
- **Exact OpenCode global instruction/auth file paths.** The design fixes the
  shared-layer approach and mounts at the paths the installed OpenCode expects;
  confirm the concrete filenames in the chosen base/OpenCode version during
  implementation and cover them with tests.
- **Whether a dedicated image-management subcommand** (for example
  `skybox image build`/`list`) is wanted beyond lazy first-use build and
  `--image` override; can be added later without changing this change's specs.
- **Automated legacy-home import helper.** v1 documents manual copying from
  `/var/lib/opencode-agent/home`; a user-side helper could be added later.
- **Future explicit bridge opt-in storage** (per-session flag vs per-launch
  `--bridge`) and future reporting of session state size; both are deferred
  and do not affect v1's opt-in/session behavior.

## Implementation decisions (settled)

This section records the concrete choices made while implementing the change so
future work can compare the code with the design. It adds detail; it does not
remove or weaken the decisions above.

### Session identity, XDG paths, and record schema

- **Session ID:** `<sanitized-basename>-<first 12 hex chars of sha256(canonical
  realpath bytes)>`. Sanitization keeps ASCII `A-Z a-z 0-9 - _ .`, replaces
  every other byte with `_`, prepends `_` when the first byte is not ASCII
  alphanumeric, maps missing/`.`/`..` basenames to `project`, truncates to 64
  bytes, and strips trailing `.` after truncation. The container name is
  `skybox-<session-id>`. Export `name` is the project basename (falling back to
  `root` for `/`).
- **XDG resolution:** `XDG_DATA_HOME` defaults to `$HOME/.local/share`,
  `XDG_STATE_HOME` to `$HOME/.local/state`, `XDG_CONFIG_HOME` to `$HOME/.config`.
  Runtime root is `$XDG_RUNTIME_DIR` when non-empty, else `/run/user/<euid>`
  when that directory exists, else `<temp_dir>/skybox-runtime-<euid>`.
  `HOME` is required.
- **Directory layout:**
  - Data: `<data-home>/skybox/sessions/<id>/{home,worktrees}`; session
    `home/.config/opencode`, `home/.local/share/opencode/auth.json` and
    `home/.local/share/opencode/credentials` mount-target placeholders are
    created too.
  - Shared agent:
    `<data-home>/skybox/agent/{config/opencode,opencode/auth.json,opencode/credentials}`;
    the `credentials/credentials.json` snapshot is created on the first
    credential export (absence means "not initialized yet").
  - Host-only state: `<state-home>/skybox/sessions/<id>/` with `record.json`,
    `origins/<export-name>`, `audit.log`, `bridge.log`, `bridge.pid`.
  - Runtime: `<runtime-home>/skybox/sessions/<id>/bridge.sock`.
  - User config: `<config-home>/skybox/config.json`.
- **Privacy/robustness:** private dirs are `0700`, record/auth/AGENTS/origin/
  pid/log/socket files and the V2 credential snapshot are `0600`;
  `ensure_private_dir`/`ensure_private_file` reject symlinks and foreign-owned
  leaves; `record.json` and the credential snapshot are written atomically via
  a sibling temp file plus rename; listing skips directories without a record
  but refuses corrupt records or a `session_id`/directory mismatch.
- **Record JSON (version 1):**
  `{"version":1,"session_id":string,"projects":[absolute strings, non-empty],"exports":[{"name":string,"path":absolute string,"source":absolute string}, ... non-empty],"image_override":null|non-empty string,"container_name":non-empty string,"bridge":null|{"socket":string,"pid_file":string}}`.
  The launcher reads the existing record before launch (missing means new;
  corrupt or symlinked records, or a record whose session ID disagrees with the
  directory, are refused), validates any stored override, and preserves an
  existing bridge field on relaunch; `skybox unmount` clears `bridge` after
  stopping the bridge.
- **Target resolution:** `skybox unmount`/`skybox session delete` resolve no
  argument from the current directory or a subdirectory (deepest matching
  project wins), exact session ID, absolute/relative project path (exact or
  subdirectory), and unambiguous basename/export name. Unknown or ambiguous
  targets refuse non-zero before touching Podman or state. Removal of state
  directories uses leaf-safe deletion that unlinks a symlink without following
  it.

### Shared agent layer

- `AgentLayer::initialize` creates the shared dirs/files if missing, never
  overwrites existing files, and rejects symlinked target files/directories:
  `config/opencode/opencode.json` defaults to
  `{"mcp":{"servers":{"skybox":{"type":"local","command":["/usr/local/bin/skybox-mcp"]}}}}`,
  `opencode/auth.json` defaults to `{}`, `opencode/credentials/` is created
  (snapshot absent until first export), and `config/opencode/AGENTS.md` starts
  with a short global-instructions placeholder.
- Mounts: shared `config/opencode/` → `<session-home>/.config/opencode` (`rw`),
  shared `opencode/auth.json` → `<session-home>/.local/share/opencode/auth.json`
  (`rw`), shared `opencode/credentials/` →
  `<session-home>/.local/share/opencode/credentials` (`ro`), shared
  `config/opencode/AGENTS.md` →
  `<session-home>/.config/opencode/AGENTS.md` (`ro`). Session histories,
  caches, databases, and user-local installs stay under `<session-home>`;
  project `AGENTS.md` stays in the project tree.
- Credential sync: before the chat TUI and before `skybox opencode auth …`
  commands, the launcher reconciles the session database with the shared V2
  snapshot (logout stale/changed ids, import missing shared entries) and after
  the chat exits or a successful credential-changing command exports back to
  the snapshot through a unique sibling temp file and rename. Sync failures
  warn and skip the post-export; corrupt snapshots warn and are preserved.
- `skybox opencode <args>` initializes the same shared layer. If the current
  directory belongs to a known session whose matching container is running, it
  runs `podman exec --interactive [--tty] --workdir <current-canonical-path>
  <container> opencode <args>` (as a child instead of `exec` when credential
  sync runs, so it can export afterwards; non-auth commands still replace the
  process). Otherwise it runs `podman run --rm --interactive [--tty]` with
  `opencode <args>` (`opencode --help` when no args): a known project
  (canonical cwd equal to or under the deepest recorded project) gets session
  home, project/session path-identical mounts, runtime dir read-only, and the
  exports descriptor; otherwise only the shared config/auth/credentials/
  global-`AGENTS.md` mounts are used with `HOME=/home/agent`, `PWD=/home/agent`,
  and an empty exports descriptor. For credential-affecting commands outside a
  known session, a private scratch `~/.local/share/opencode` directory under
  `$XDG_RUNTIME_DIR/skybox/auth-<pid>` is mounted at
  `/home/agent/.local/share/opencode` for the pre-sync, command, and
  post-export invocations and removed afterwards. No host `opencode` or `sudo`
  is used, and no session record is created or modified.

### Container runtime, argv, and labels

- Persistent creation: `podman run --detach --name skybox-<id> --label
  skybox.managed=true --label skybox.session=<id> --label skybox.image=<name>
  --label skybox.image_ref=<effective-image-reference> --label
  skybox.config=<mount/env fingerprint> --label skybox.project=<canonical-project>
  --userns=keep-id:uid=1000,gid=1000 --user 1000:1000 --pull=never
  --cap-drop=all --security-opt=no-new-privileges --pids-limit=2048 --tmpfs
  /tmp:rw,nosuid,nodev,size=1g --workdir <project> --env ... --volume ...
  <image-ref> sleep infinity`.
- Environment: `HOME=<session-dir>/home`, `PWD=<project>`,
  `XDG_CONFIG_HOME=<home>/.config`, `XDG_DATA_HOME=<home>/.local/share`,
  `XDG_STATE_HOME=<home>/.local/state`, `XDG_CACHE_HOME=<home>/.cache`,
  `SKYBOX_BRIDGE_SOCKET=/run/skybox/bridge.sock`, and `SKYBOX_EXPORTS=<JSON
  descriptor>`.
- Volumes: project path-identical `rw`, session data path-identical `rw`,
  shared config/auth/credentials/AGENTS as above, runtime dir →
  `/run/skybox:ro`. There is no host home, SSH, host credential, `/usr`,
  toolchain, or state-directory mount, no `--uidmap`/`:idmap`, and no rootful
  mode. Tests assert both required flags and forbidden mounts.
- Lifecycle: `ensure_container` inspects the named container first via
  `podman container exists` (distinguishing missing from Podman errors), then
  compares its labels (including the `skybox.image_ref` and `skybox.config`
  fingerprint of every mount/env path and exports descriptor); matching +
  running is reused (second terminal), matching + stopped is started, missing
  or label-mismatched is `rm --force` then recreated. The container command is
  `podman exec -it <name> opencode`, spawned as a child while `skybox` keeps
  its host cwd and ignores terminal interrupts; no host server, sidecar, health
  check, or port publish exists.
- Project-path guard: before session/state creation or mounting, `skybox`
  rejects canonical project paths that are `/`, `$HOME`, protected system
  directories/subtrees (`/usr`, `/etc`, `/bin`, `/sbin`, `/lib*`, `/boot`,
  `/dev`, `/proc`, `/sys`, `/run`, `/root`, `/var/lib`, `/home`, `/tmp`, `/opt`
  ancestors/equal), ancestors of the home/XDG roots, or anything inside the
  skybox data/state/config/runtime trees. A known-session `skybox opencode`
  applies the same guard to the recorded project; standalone `skybox opencode`
  from any directory mounts no project.
- One-off containers use the same flags/labels/security options/mount layout but
  are `--rm --interactive [--tty]`, have no `--name`, and run `opencode ...`.
  `skybox list` prints `PROJECT  SESSION  IMAGE  STATE` where state comes from
  `podman inspect` (`running`/`stopped`, `stopped` if Podman is absent);
  `skybox --version` prints `skybox <CARGO_PKG_VERSION>` (2.1.0 in this
  release).

### Configuration and images

- Config parsing accepts only top-level `default_image`, `projects`, `images`;
  image names start with a lowercase ASCII letter/digit and use lowercase
  letters/digits/`_`/`.`/`-` up to 128 chars; `default` is reserved; prebuilt
  references are non-empty trimmed strings with no leading `-` or
  whitespace/control chars; Containerfile/context and project prefixes must be
  absolute without `..`, with the Containerfile a readable regular file and the
  context an existing directory. Project prefix match is component-wise longest
  (`/src` does not match `/src-other`); an optional `"name": "reference"`
  shorthand is accepted for prebuilt images. Validation and image planning
  happen before any directory, record, or container change.
- Built-in `default` plan uses
  `<images-dir>/default/{Containerfile,skybox-mcp}` where `images-dir` is
  `/usr/share/skybox/images`, overridable by `SKYBOX_IMAGES_DIR` (development
  sets it explicitly; no checkout path is compiled in); both files must exist.
  Local containerfile/built-in tags are `localhost/skybox/<name>:<version>`
  (`localhost/skybox/default:2.1.0` here); prebuilt references are pulled if
  absent. Lazy preparation is `podman image exists` → `podman build --tag
  --file <cfile> <context>` or `podman pull <ref>`; a failure prints a
  diagnostic, exits non-zero, and leaves project/session state untouched.
  Built-in image contents are Arch + OpenCode + `skybox-mcp` + git/OpenSSH/gh/
  ripgrep with no baked credentials; mount-target placeholders for
  `$HOME/.config/opencode` (including `AGENTS.md`),
  `$HOME/.local/share/opencode/auth.json`, and
  `$HOME/.local/share/opencode/credentials` are created in the image.
- Overrides: `--image <name>` is validated before preflight/state, stored as
  `record.image_override`, and reused on later launches (sticky in v1; to return
  to project selection, set `image_override` to `null` or delete/recreate the
  session). Effective-image or label changes recreate the container preserving
  session state; `skybox list` reports the effective image (override else
  project prefix else default).

### Preflight and test seams

- Preflight checks all conditions and reports every error together before any
  image build, container creation, or state creation: Podman present; `podman
  info --format {{.Host.Security.Rootless}}` must print `true`; `/etc/subuid`
  and `/etc/subgid` need a range matching the username or numeric uid with count
  > 0; `newuidmap`/`newgidmap` must exist, be executable, and be privileged via
  root-owned setuid bit or `getcap` containing `cap_setuid`/`cap_setgid`;
  unprivileged user namespaces check `/proc/sys/kernel/unprivileged_userns_clone`
  (or `/proc/sys/user/max_user_namespaces` if absent) and reject 0/unknown.
  Remediation hints name `sudo usermod --add-subuids/--add-subgids …` +
  `podman system migrate`, `shadow`, `libcap`/`getcap`, and the `sysctl`
  unprivileged-userns setting.
- Developer/test seams (not user configuration): `SKYBOX_PODMAN` (Podman binary
  path/name; defaults to `podman` on `PATH`), `SKYBOX_IMAGES_DIR` (built-in
  image context), `SKYBOX_BRIDGE` (bridge binary, default
  `/usr/bin/skybox-bridge`), `SKYBOX_SUBUID_PATH`, `SKYBOX_SUBGID_PATH`,
  `SKYBOX_UNPRIVILEGED_USERNS_CLONE_PATH`, and `SKYBOX_VM` (VM binary, default
  `/usr/bin/skybox-vm`). The CLI integration suite uses a fake `podman` script
  plus temporary XDG dirs and these fixtures so kernel user namespaces are not
  required for automated tests.

### Bridge process, snapshots, and MCP wire details

- **Launch args:** `skybox-bridge --socket <abs-path-named-bridge.sock>
  --state-dir <abs-state-dir> [--parent-pid <pid>]`. The launcher passes only
  `--socket` and `--state-dir`, starting it with `setsid --fork`, cwd `/`,
  stdin `/dev/null`, and stdout/stderr appended to `<state-dir>/bridge.log`
  (`0600`). It writes `<state-dir>/bridge.pid` (`0600`) and reuses a recorded
  live PID that matches the state-dir argv plus an existing socket; a live PID
  without its socket is terminated and restarted. Failure to start is printed
  as `capabilities disabled` and does not abort the chat launch.
- **Persistence/lifecycle:** the bridge is session-scoped and does not watch the
  invoking `skybox` client (no `--parent-pid` from the launcher), so a second
  terminal reuses it and it remains until `skybox unmount` or `skybox session
  delete` (or record/socket removal) or a signal. This intentionally replaces
  the old per-client watcher; the `--parent-pid` option remains for a manually
  supervised bridge. `skybox unmount` removes container, socket dir, socket and
  pid file, clears record.bridge, and keeps state/origins/audit; `session
  delete` does the same and removes data/state/runtime directories.
- **Socket/state validation:** the bridge requires socket basename `bridge.sock`,
  socket dir and state dir to be non-symlink directories owned by the bridge
  UID with no group/other permissions; it opens state dir, `origins/`, and
  `audit.log` (`0600`, append) with `O_NOFOLLOW`/directory FDs; socket is
  `0600`; signal handlers clean up the socket only if the inode is still ours
  and the pid file only if it still holds our PID. `skybox-bridge` writes
  `record.json`-driven refusals/audit records; `origins/` is created `0700`.
- **Origin snapshot:** during launch, after the record is written and before
  container ensure, the launcher runs `git -C <canonical-project> config --get
  remote.origin.url` on the host and atomically writes
  `<state-dir>/origins/<export-name>` (JSON `{"source":"<canonical-project>",
  "remote":"<url>"}`, `0600`); if there is no/empty origin it removes a stale
  snapshot. Snapshot errors warn that capabilities for that export will be
  refused.
- **Per-call validation:** the bridge opens `record.json` fresh with
  `O_NOFOLLOW` on every call (missing/corrupt refused; version 1; non-empty
  absolute `projects`, non-empty `exports` with valid names and absolute
  path/source), resolves `repo` against the recorded
  project allowlist with lexical + realpath containment in
  `skybox-policy::resolve_export`, verifies git toplevel/common/gitdir under
  allowed roots and rejects symlinked git storage; reads `origins/<name>` with
  `O_NOFOLLOW` and requires its `source` realpath to equal the resolved export
  root; checks current `git config --get-all remote.origin.url` has exactly one
  URL matching the recorded remote, rejects local `url.*` rewrites, and requires
  a GitHub SSH remote. Fixed verbs, argv-only/no-shell, branch prefixes, base
  probing never pushed, issue bounds, and bounded audit fields are unchanged
  (D21/D22). All remote commands still go through `skybox-egress` and only
  `skybox-bridge` links it.
- **MCP shim:** `skybox-mcp` uses the fixed socket `/run/skybox/bridge.sock`
  (overridable by `SKYBOX_BRIDGE_SOCKET`), lazily connects per `tools/call`,
  answers `initialize`/`ping`/`tools/list`/`resources/list`/`prompts/list`
  locally, and maps missing/non-socket to the no-bridge error, connect/timeout
  failures to no-running-bridge, and bridge errors to tool errors.
  `skybox://exports` parses `SKYBOX_EXPORTS` strictly as
  `{"exports":[{"name","path","source"}]}` (absent/empty yields
  `{"exports":[]}`; malformed is a JSON-RPC resource error `-32603`), lists only
  the session's exported project(s), calls no bridge, and exposes no write verb.
  `skybox-policy` and `skybox-mcp` remain free of `Command`/network I/O and
  `skybox-egress` (D14).

### Alternatives settled during implementation

- **Per-client bridge watcher (old D12/D23 lifetime) vs session-scoped persistent
  bridge:** the launcher deliberately starts the bridge without `--parent-pid`
  so it lives until `skybox unmount`/`session delete`; a watcher would kill
  capabilities when the attaching terminal exits and fight the second-terminal
  reuse model. `--parent-pid` remains available for an externally supervised
  bridge. `skybox unmount`, `session delete`, or removing the host-only record
  is the revocation boundary; the bridge re-reads the record every call.
- **Read-write runtime mount vs read-only socket-only mount:** the runtime
  directory is mounted `:ro` at `/run/skybox` and only contains `bridge.sock`;
  a read-write mount would let the container replace host artifacts/state next
  to the socket. Bridge state and origins stay host-only.
- **Sticky per-session image override vs clearing it implicitly:** v1 keeps
  `--image` in the host-only record across launches/recreations and has no
  implicit clear when project config changes; the user explicitly edits
  `image_override` to `null` or deletes/recreates the session. An image
  management/clear command remains deferred (see Open Questions).

### Packaging and release target

- Product version is bumped to **2.1.0** (root `Cargo.toml`; `pkgrel` 1, D17).
  Built-in/user containerfile local tags use that version.
- `packaging/PKGBUILD` adds `podman`, `shadow`, `libcap`, `git`, and
  `util-linux` (`setsid`) to `depends`, drops host `opencode`/`curl` where no
  longer used, keeps optional `github-cli`/`openssh` and VM optdepends,
  installs built-in image definition/context at
  `/usr/share/skybox/images/default/{Containerfile,skybox-mcp}` (the
  `Containerfile` from `source=()` and the built `skybox-mcp` binary), and
  removes the old service/sidecar/tmpfiles from `source=()`/`package()`.
  Because makepkg resolves local sources by basename in `$startdir`, the
  tracked `packaging/Containerfile` symlink points at
  `images/default/Containerfile`; `updpkgsums` and `makepkg -f` follow it to
  the canonical definition and matching checksum.
- `packaging/opencode-skybox.install` performs idempotent upgrade cleanup:
  stop/disable the old service, remove old password/sidecar scaffolding, delete
  the old system account without `-r`, remove the old group only if empty, and
  create no new system account/group/password. It preserves
  `/var/lib/opencode-agent` untouched and prints manual migration/cleanup
  instructions. `pre_remove` keeps the VM warning; `pacman -R` preserves
  legacy data and prints cleanup. Rootless session containers are user-scoped
  and are not a system service.

## Verification notes

- **Automated coverage implemented and run:** unit tests in every workspace
  crate (session paths/IDs/XDG defaults, record round-trip/corruption/symlink
  handling and target resolution, config schema/longest prefix/precedence,
  image planning/tags, Podman argv/mount allowlist/forbidden mounts/one-off
  modes, preflight checks with fake probes, bridge origin snapshots/args/stop/
  reuse, bridge/MCP/policy/type protocol and validation tests) plus fake-Podman
  CLI integration tests in `crates/skybox-cli/tests/container_sessions.rs`
  (`mise run test-container`): first launch state/shared agent/container argv,
  host cwd/process-group check, reuse/start/recreate and symlink spelling,
  worktree survival, shared config vs per-session data, image
  selection/override/recreation and prebuilt pull, stale `skybox.image_ref`/
  `skybox.config` label recreation, invalid config and failed build/pull
  leaving state untouched, list/unmount/delete/`--unmount`, running container
  exec vs stopped/standalone one-off `skybox opencode`, shared V2 credential
  snapshot reconciliation/export (chat launch import and post-export, stale
  logout plus import on auth commands, empty-snapshot authority, corrupt
  snapshot preservation, one-off scratch data dir import/login/export and
  cleanup), opt-in bridge lifecycle
  (including session delete), protected-project-path refusal, CLI
  help/version/argument rejection, built-in Containerfile install-target
  validation, and preflight failures. Bridge tests also reject empty/invalid
  export records and private-file handling tightens existing modes and rejects
  symlinks/directories. `mise run test` runs workspace tests, `mise run test-vm`
  runs the separate VM crate tests, and `mise run check-egress` checks D14.
  `mise exec -- openspec validate --all --strict` passes. `makepkg -f` in
  `packaging/` succeeded and the package contents were inspected (binaries
  plus `/usr/share/skybox/images/default/{Containerfile,skybox-mcp}`, no old
  unit/sidecar/tmpfiles or `$srcdir` path warning); `updpkgsums` matches the
  image Containerfile; `sh -n` and a path-rewritten temp-fixture simulation of
  the `.install` hooks passed idempotence and legacy-data preservation checks.
  A host preflight check against the real `/etc/subuid`, `newuidmap`
  capabilities, and unprivileged-userns settings (with a fake Podman rootless
  probe) passed, and simulated missing-subuid failures were covered by tests.
- **Not runnable in the implementing sandbox (honest gaps):** live rootless
  Podman checks (including a real `podman inspect` on a created container,
  kernel `keep-id` ownership/subuid mapping, userns behavior, and actual
  build/pull/run of the Arch-based image plus runtime package refusal/W^X tool
  checks) could not run because unprivileged user namespace cloning is blocked
  here (Podman cannot start rootless); `/dev/kvm` is absent so live VM
  acceptance could not run; no fresh Arch install, root/pacman install/upgrade/
  remove cycle, or real `gh`/SSH GitHub capability calls were available. Those
  checks remain tracked in `openspec/changes/acceptance-pass/tasks.md`, the
  unchecked live-check tasks in this change's `tasks.md`, and tasks 8.2–8.4;
  fake-Podman integration tests and static Containerfile/install checks
  validate argv, state sequencing, and packaging scripts but cannot substitute
  for the kernel-level install/upgrade/runtime checks.
- **Documentation verification:** all fenced `nu` examples in `README.md` were
  extracted and parsed with `nu --ide-check 100` with no error diagnostics;
  `mise tasks` lists the test helpers; README/AGENTS/config references were
  checked against implemented paths, flags, config keys, and layout.
