# opencode-skybox

Run an agent harness (OpenCode by default, or pi) and its MCP children in one **rootless Podman container per project
session**, with only the project and per-session state mounted and a
human-owned capability bridge as the only holder of GitHub/SSH authority.

The agent gets a disposable, reproducible container image, its own session home,
and the project directory; it never gets your host home, SSH keys, host
credentials, or host toolchain. Project and session state are bind-mounted at
their **identical absolute host paths**, so files created in the container are
owned by you and git worktrees stay valid on the host and after the container is
recreated. Container stop, kill, or removal never deletes state; deletion is
explicit.

---

## Why this exists

A coding agent reads files, runs shell commands, and writes files. Running it as
your own host account would give it your SSH keys, browser profile, and every
other project, and harness permission rules are a guardrail rather than a
boundary. The old model solved that with a dedicated OS account, a systemd
service, and per-project idmapped bind mounts.

This model replaces that machinery with:

- **rootless Podman namespaces** plus an **explicit bind-mount allowlist** for
  each session;
- **one persistent container per canonical project directory**, using
  `--userns=keep-id:uid=1000,gid=1000` so the container's non-root agent user
  maps to you and files it creates in the mounts are stored as you;
- **images for toolchains** (a built-in `default` image plus user-registered
  images/Containerfiles), so no host tool directories are mounted and system
  packages cannot be installed at runtime;
- **one opt-in, human-owned capability bridge per session** for the four fixed
  GitHub verbs (`open_pr`, `list_issues`, `get_issue`, `create_issue`).

The boundary is rootless Podman namespaces + explicit bind mounts + the
human-owned bridge. `keep-id` is deliberately fail-open: container uid 1000 is
your uid, so a mistaken extra host mount or a container escape runs with your
authority. The container still has no host home, credentials, or toolchain
mounted, container root maps to a subordinate uid, and the container is not a
hypervisor boundary — use the disposable `vm/` guests for untrusted code. See
[Security model and limitations](#security-model-and-limitations).

---

## Requirements

- Linux with **rootless Podman** and unprivileged user namespaces enabled.
  Arch enables them by default; `linux-hardened` may disable them.
- `/etc/subuid` and `/etc/subgid` ranges for your user, and privileged
  `newuidmap`/`newgidmap` helpers (setuid-root or file capabilities
  `cap_setuid`/`cap_setgid`, from `shadow`/`libcap`).
- `git` (origin snapshots, the capability bridge) and `util-linux` (`setsid` for
  starting the bridge; only required when you pass `--bridge`).
- Network access on first use to pull the image base or a registered prebuilt
  image (unless already cached locally).
- Building the package needs `cargo`; the installed binaries need no Python or
  Rust runtime.
- For capabilities: `gh` (`github-cli`) authenticated as **you** for
  `github.com`, and an SSH `origin` remote (for example an alias from your
  `~/.ssh/config`). Both are optional.
- For `skybox vm`: x86_64, `/dev/kvm`, and the optional `libvirt`, `qemu-base`,
  `qemu-img`, `cloud-image-utils`, and `passt` dependencies.

Install the rootless prerequisites on Arch if they are missing:

```nu
sudo pacman -S --needed podman shadow libcap
sudo usermod --add-subuids 165536-231071 --add-subgids 165536-231071 $env.USER
podman system migrate
```

Pick a subuid/subgid range that does not overlap an existing entry in
`/etc/subuid`/`/etc/subgid`, then run `podman system migrate` so Podman's pause
process picks it up. Verify rootless mode after the setup:

```nu
podman info --format '{{.Host.Security.Rootless}}'
```

That should print `true`. Do not run `skybox` as root. `skybox` runs a preflight
before building or starting anything and prints every failure with an actionable
fix (missing `podman`, rootful Podman, missing subuid/subgid ranges, missing or
unprivileged `newuidmap`/`newgidmap`, or disabled/unverifiable unprivileged user
namespaces).

The built-in `default` image is Arch-based and includes OpenCode, `git`,
OpenSSH, `gh`, and `ripgrep`; the built-in `pi` image is Arch-based with
Node.js/npm and a pinned `pi` package. The credential-free `skybox-mcp` shim is
not baked into images but bind-mounted read-only from `/usr/bin/skybox-mcp` into
every container. Toolchains belong in images; see
[Images, configuration, and tooling](#images-configuration-and-tooling).

---

## Install and upgrade

The package installs under `/usr`:

```nu
sudo pacman -U ./opencode-skybox-2.2.0-1-x86_64.pkg.tar.zst
```

- `/usr/bin/skybox`, `/usr/bin/skybox-bridge`, a statically linked
  `/usr/bin/skybox-mcp`, and on x86_64 `/usr/bin/skybox-vm`.
- Built-in image definitions at
  `/usr/share/skybox/images/default/Containerfile` (OpenCode) and
  `/usr/share/skybox/images/pi/Containerfile` (pi). No `skybox-mcp` copy is
  installed in the image context: the launcher mounts `/usr/bin/skybox-mcp`
  read-only at `/usr/local/bin/skybox-mcp` in every container.
- It depends on `podman`, `shadow`, `libcap`, and `git` (with optional
  `github-cli`/`openssh` and VM optdepends). There is **no** system service,
  system account, group, password file, tmpfiles rule, coding root, or
  per-project `sudo mount` to set up. Session containers run in your own rootless
  Podman storage.
- `packaging/PKGBUILD` derives `pkgver` from the root `Cargo.toml` and owns only
  `pkgrel`; the workspace and `vm/` are built offline in `prepare()`/`build()`
  with locked dependencies. See [Releasing](#releasing).

Upgrading from a pre-container install is described in
[Legacy migration and cleanup](#legacy-migration-and-cleanup-pre-container-installs).
Legacy data: upgrading preserves `/var/lib/opencode-agent`; it does not copy
credentials or scratch data automatically.

---

## Quick start

In a project directory:

```nu
cd $"($env.HOME)/projects/my-app"
skybox
```

On the first launch, `skybox`:

1. validates `$XDG_CONFIG_HOME/skybox/config.json` (default
   `~/.config/skybox/config.json`) and resolves the effective image and harness;
2. runs the rootless Podman preflight;
3. prepares the image (lazily building the built-in `default`/`pi` image or
   pulling a registered prebuilt image) — a failure refuses the session without
   changing project or session state;
4. creates the host-only session record and per-session XDG directories, and
   initializes the selected harness's shared agent layer;
5. starts or reuses the detached session container
   `skybox-<session-id>`, and
6. runs the selected harness's chat client as a child with
   `podman exec -it skybox-<session-id> <harness-binary>` (`opencode` by default,
   or `pi`).

`skybox` stays the terminal's foreground process-group leader with its working
directory in the host project (so terminal features that track the foreground
process cwd stay on the host path), while the harness runs inside the container
at the path-identical project path.

Use `skybox --help` for usage and `skybox --version` for the product version. A
second terminal in the same project runs `skybox` and attaches to the same
running container. If the container was stopped, `skybox` starts it; if it was
killed or removed (or the host rebooted), `skybox` recreates it from the same
state.

`skybox` accepts only its own leading flags and **never forwards harness flags
implicitly**:

```text
skybox [--bridge] [--image <name>] [--harness <name>]
                                       start or attach this project's session
skybox list                            list sessions
skybox unmount [project|id]            close a session, keep its state
skybox session delete [project|id]     delete a session's container and state
skybox agent <harness> <...>           run an agent-side harness CLI
skybox opencode <...>                  compatibility alias for agent opencode
skybox vm <...>                        manage the disposable test VM
```

For provider login, MCP registration, and other agent-side harness commands,
use the explicit agent-side CLI (it reuses a matching running session container
or falls back to a one-off container; it never runs a host harness binary or
`sudo`):

```nu
skybox agent opencode auth login
skybox agent opencode mcp list
skybox agent pi auth login
skybox agent pi --help
```

See [Shared agent configuration and first-time setup](#shared-agent-configuration-and-first-time-setup).

---

## How a session works

### Session identity

In v1, one canonical project directory maps to one persistent logical session.
The session ID is:

```text
<sanitized-basename>-<first 12 hex chars of sha256(canonical realpath)>
```

- A symlinked or relative spelling resolves to the same canonical realpath and
  therefore the same session.
- Different project directories get different sessions; colliding basenames are
  separated by the hash.
- The readable basename is sanitized for paths and container names: ASCII
  letters/digits/`-`/`_`/`.` are kept, other bytes become `_`, a leading non-alnum
  gets `_`, `.`/`..`/missing become `project`, and the slug is bounded to 64
  bytes. The container name is `skybox-<session-id>`.
- Multiple/named sessions per project and multi-project sessions are deferred to
  v2.

Run `skybox` from the directory you want as the project root. `skybox` refuses
to export protected host paths (`/`, `$HOME`, system directories such as
`/usr`/`/etc`/`/root`/`/var/lib`, ancestors of the host home or XDG/skybox
state roots, or paths inside the shared/session state directories), so a
mistake cannot mount the host home, host-only state, or toolchains into the
container. `skybox unmount` and `skybox session delete` also accept a
subdirectory of a known session project when resolving the current directory.

### Paths and layout

`skybox` follows XDG bases, defaulting to the standard locations under `$HOME`:

| Purpose | Path | Notes |
|---|---|---|
| Session data | `$XDG_DATA_HOME/skybox/sessions/<session-id>/` (default `~/.local/share/skybox/sessions/<session-id>/`) | Mounted read-write at the identical absolute path. Contains `home/` (container `$HOME`: histories, caches, user-local installs) and `worktrees/` (git worktrees and scratch). |
| Shared agent layer | `$XDG_DATA_HOME/skybox/agent/` (default `~/.local/share/skybox/agent/`) | Per selected harness: OpenCode uses `config/opencode/` → `<session-home>/.config/opencode`, `opencode/auth.json` → `<session-home>/.local/share/opencode/auth.json`, and read-only `config/opencode/AGENTS.md` → `<session-home>/.config/opencode/AGENTS.md`. Pi uses `pi/` → `<session-home>/.pi/agent` (writable) with `mcp.json`, `auth.json`, and read-only `AGENTS.md` → `<session-home>/.pi/agent/AGENTS.md`. |
| Host-only session state | `$XDG_STATE_HOME/skybox/sessions/<session-id>/` (default `~/.local/state/skybox/sessions/<session-id>/`) | **Never mounted.** Holds `record.json`, `origins/<export-name>`, `audit.log`, `bridge.log`, and `bridge.pid` (mode `0700` directory; files `0600`). |
| Runtime bridge dir | `$XDG_RUNTIME_DIR/skybox/sessions/<session-id>/` | Contains only `bridge.sock`; mounted read-only at `/run/skybox`. If `XDG_RUNTIME_DIR` is unset, falls back to `/run/user/<euid>` when that directory exists, then a per-user temp dir. |
| User config | `$XDG_CONFIG_HOME/skybox/config.json` (default `~/.config/skybox/config.json`) | Image and harness selection; validated before state changes. |

The shared agent layer is intentionally separate from per-session state: login,
harness configuration/MCP registration, and global instructions are shared per
harness across projects, while histories, caches, and user-local installs stay
in each session's `home/`. Pi session storage is redirected per session with
`PI_CODING_AGENT_SESSION_DIR=<session-home>/.local/share/pi/sessions`. Project
`AGENTS.md` files stay in the project tree.

The host-only record is a JSON document owned by the launcher and read by the
capability bridge. Its schema (`version` is currently `1`):

```json
{
  "version": 1,
  "session_id": "my-app-0123456789ab",
  "projects": ["/home/you/projects/my-app"],
  "exports": [
    {
      "name": "my-app",
      "path": "/home/you/projects/my-app",
      "source": "/home/you/projects/my-app"
    }
  ],
  "image_override": null,
  "harness_override": null,
  "container_name": "skybox-my-app-0123456789ab",
  "bridge": null
}
```

`harness_override` is optional for legacy records: missing or `null` means the
configured `default_harness` (or `opencode` when unset), and `--harness <name>`
stores a sticky override in this field.

When a session bridge is running, `bridge` is
`{"socket": "<runtime-dir>/bridge.sock", "pid_file": "<state-dir>/bridge.pid"}`.
`path` and `source` are identical because mounts are path-identical; `name` is
the project basename (or `root` for `/`). Missing records are treated as new
sessions by `skybox`; corrupt or symlinked records are refused rather than
silently overwritten or trusted.

### Container mounts and flags

The persistent session container is created detached with the session ID,
image, and canonical project path recorded as labels:

- labels: `skybox.managed=true`, `skybox.session=<session-id>`,
  `skybox.image=<image-name>`, `skybox.image_ref=<effective-image-reference>`,
  `skybox.harness=<effective-harness>`, `skybox.config=<mount/env fingerprint>`,
  `skybox.project=<canonical-project-path>`;
- `--userns=keep-id:uid=1000,gid=1000` — image non-root uid/gid 1000 maps to
  your invoking user; container root maps to a subordinate uid;
- `--user 1000:1000` — explicitly non-root even if a user image defaults to
  root; `--pull=never` — run only the image prepared above;
- `--cap-drop=all`, `--security-opt=no-new-privileges`, `--pids-limit=2048`;
- `--tmpfs /tmp:rw,nosuid,nodev,size=1g` — private, ephemeral `/tmp`;
- no `--uidmap` or `:idmap` mounts in v1.

The complete bind-mount list is:

| Host source | Container target | Mode |
|---|---|---|
| canonical project directory | same absolute path | `rw` |
| session data directory `<session-dir>` | same absolute path | `rw` |
| shared OpenCode `config/opencode/` | `<session-home>/.config/opencode` | `rw` |
| shared OpenCode `opencode/auth.json` | `<session-home>/.local/share/opencode/auth.json` | `rw` |
| shared OpenCode `config/opencode/AGENTS.md` | `<session-home>/.config/opencode/AGENTS.md` | `ro` |
| shared pi `pi/` | `<session-home>/.pi/agent` | `rw` |
| shared pi `pi/AGENTS.md` | `<session-home>/.pi/agent/AGENTS.md` | `ro` |
| `/usr/bin/skybox-mcp` | `/usr/local/bin/skybox-mcp` | `ro` |
| session runtime dir `<runtime-dir>` | `/run/skybox` | `ro` |

Only the selected harness's shared mounts are present: the three OpenCode rows
for `opencode`, or the two pi rows for `pi`.

The container gets `HOME=<session-dir>/home`, `PWD=<project>`, XDG bases inside
the session home, `SKYBOX_BRIDGE_SOCKET=/run/skybox/bridge.sock`,
`SKYBOX_EXPORTS=<launcher descriptor JSON>`, and descriptor-provided harness
environment (for pi, `PI_CODING_AGENT_SESSION_DIR=<session-home>/.local/share/pi/sessions`).
It gets **no** host home, SSH keys, credentials, `/usr` directory,
cargo/node/mise, or other host toolchain mounts.
The single file `/usr/bin/skybox-mcp` is the only host `/usr` path mounted: it
is validated as a regular executable before image/state changes and mounted
read-only at `/usr/local/bin/skybox-mcp` for persistent and one-off containers
alike. Container networking/egress is open (there is no egress filter).

The persistent container runs `sleep infinity` detached. The chat command is a
child of `skybox`:

```text
podman exec -it skybox-<session-id> <harness-binary>
```

`skybox` keeps its own cwd in the host project and stays the foreground
process-group leader while the TUI runs. On the next launch, a matching running
container is reused; a matching stopped container is started; a container whose
session/image/image_ref/harness/config/project labels do not match (for example
after an image or harness change, XDG path change, or a manual `podman rm`) is
removed and recreated.
The container writable layer is
disposable; the project, session data, and host-only state stay outside it.

### Shared agent configuration and first-time setup

The first launch initializes the shared layer under
`$XDG_DATA_HOME/skybox/agent/` if files are missing; existing files are never
overwritten and symlinks are rejected:

OpenCode uses the existing layout:

- `config/opencode/opencode.json` — default OpenCode config registering the
  in-container `skybox` MCP server:

  ```json
  {
    "mcp": {
      "servers": {
        "skybox": {
          "type": "local",
          "command": ["/usr/local/bin/skybox-mcp"]
        }
      }
    }
  }
  ```

- `opencode/auth.json` — provider authentication, initially `{}`;
- `config/opencode/AGENTS.md` — global instructions for every session, mounted
  read-only inside containers. Edit it on the host. Project `AGENTS.md` files
  remain in their project trees.

Pi uses `$XDG_DATA_HOME/skybox/agent/pi/` mounted writable at
`<session-home>/.pi/agent`:

- `pi/mcp.json` — default pi MCP config registering `skybox` as a stdio server
  at `/usr/local/bin/skybox-mcp`:

  ```json
  {
    "mcpServers": {
      "skybox": {
        "command": "/usr/local/bin/skybox-mcp"
      }
    }
  }
  ```

- `pi/auth.json` — provider authentication, initially `{}`;
- `pi/AGENTS.md` — global pi instructions, mounted read-only at
  `<session-home>/.pi/agent/AGENTS.md`.

Pi session files stay per-session under
`<session-home>/.local/share/pi/sessions` via `PI_CODING_AGENT_SESSION_DIR`.
The shared config directory is writable by the agent so logins, plugin/extension
additions, and MCP edits persist across sessions; global `AGENTS.md` is mounted
read-only so a session cannot silently rewrite instructions for future projects.
Host `~/.config/opencode` and `~/.pi` are never mounted or read.

Provider login (run from any directory; it does not require a running session
container):

```nu
skybox agent opencode auth login
skybox agent pi auth login
```

`skybox agent <harness> <args>` runs the named harness CLI (`<binary> <args>`,
or `<binary> --help` with no args) using the effective image and that harness's
shared agent configuration. `skybox opencode <args>` remains a compatibility
alias for `skybox agent opencode <args>`. When the current directory belongs to
a known session whose running container has the same `skybox.harness` label, it
runs `podman exec --interactive [--tty] --workdir <current-canonical-path>
<container> <binary> <args>` in that container. Otherwise it runs a one-off
container (`podman run --rm --interactive`, plus `--tty` when stdin/stdout are
terminals). It never reuses a container for a different harness, changes the
session record, or uses a host harness binary or `sudo`.

- From a known session project (including a subdirectory) with no matching
  running container: the one-off container uses the session home, mounts the
  project and session data path-identically, mounts that harness's shared layer
  (plus the read-only `skybox-mcp` shim), exposes the session runtime dir
  read-only, and passes the session exports descriptor.
- From any other directory: the one-off container uses only the harness's
  shared config/auth/global `AGENTS.md` mounts, the read-only `skybox-mcp` shim
  mount, `HOME=/home/agent`, and no project/session mounts.

MCP registration is already in the default `opencode.json` / pi `mcp.json`; the
equivalent explicit OpenCode commands are:

```nu
skybox agent opencode mcp add skybox --global -- /usr/local/bin/skybox-mcp
skybox agent opencode mcp list
```

If you want direct tool names rather than Code Mode in OpenCode, add
`"codemode": false` to the `skybox` server entry in the shared `opencode.json`;
`mcp add` cannot set that field. For pi you can edit the shared writable
`mcp.json` directly.

---

## CLI reference

```text
skybox [--bridge] [--image <name>] [--harness <name>]
skybox list
skybox unmount [project|id]
skybox session delete [project|id]
skybox agent <harness> <...>
skybox opencode <...>                  # compatibility alias
skybox vm <...>
skybox --help | -h
skybox --version | -V
```

### Plain `skybox`

Starts or attaches the current canonical project's session, optionally starting
its capability bridge and using per-session image or harness overrides.
`skybox --help` and `skybox --version` are skybox's own help and version (the
latter prints `skybox <version>`). `--unmount` is retired and refused with the
`skybox unmount [project]` hint (exit code 2). Unknown flags/subcommands are
rejected with the `skybox agent <harness>` hint rather than forwarded to a
harness.

- **`--bridge`** — opt in to the human-owned capability bridge for this session
  (one bridge/socket per session, persistent until `skybox unmount` or
  `skybox session delete`). It starts or reuses the bridge after the session
  record and container are ensured. Without `--bridge`, no bridge process is
  started.
- **`--image <name>`** (also `--image=<name>`) — validate and store a
  per-session image override in `record.json`. The override persists across
  launches and container recreations, takes precedence over project config and
  the default, and is shown by `skybox list`. A different effective image
  recreates the container while preserving session state. Because the override
  is sticky, use a different `--image` to change it; to return to project
  selection, edit `image_override` to `null` in the host-only `record.json` or
  delete and recreate the session.
- **`--harness <name>`** (also `--harness=<name>`) — validate and store a sticky
  per-session harness override (`opencode` or `pi`) in `record.json`. Precedence
  is session override > configured `default_harness` > `opencode`. A harness
  change recreates the container with the new shared mounts/environment/label
  while preserving session state; invalid names are refused before preflight or
  state changes.

### `skybox list`

Prints known sessions from the host-only state records as columns:

```text
PROJECT  SESSION  IMAGE  HARNESS  STATE
```

`STATE` is `running` or `stopped` (or `stopped` if Podman is unavailable). With
no sessions it prints `skybox: no sessions`. It works without a running
container and ends with a `close one: skybox unmount <project|id>` hint.

### `skybox unmount [project|id]`

Closes a session **without deleting its state**: stops and removes its container
and bridge, removes the runtime socket directory and clears `bridge` in the
record. Session data (`home/`, `worktrees/`) and host-only state (record,
origins, audit/logs) remain, so running `skybox` again recreates the container
with the same history, caches, and worktrees.

The target is resolved from:

- no argument: the current directory or a subdirectory of a known project
  (deepest matching project wins);
- a listed session ID;
- a project path (absolute or relative, exact or a subdirectory); or
- an unambiguous project basename/export name.

Unknown or ambiguous targets are refused non-zero without changing anything.
`skybox --unmount` remains refused in favour of `skybox unmount [project]`.

### `skybox session delete [project|id]`

Explicitly deletes a session: stops/removes its container and bridge, then
deletes the session data directory, host-only state directory, and runtime
directory. The project tree and other sessions are untouched. Target resolution
and unknown/ambiguous refusal match `skybox unmount`. There is no automatic
garbage collection in v1; state stays until explicit deletion.

### `skybox agent <harness> <args>`

Runs `<harness> <args>` in a container context (see
[Shared agent configuration and first-time setup](#shared-agent-configuration-and-first-time-setup)).
`harness` is a built-in harness name (`opencode` or `pi`); `skybox opencode
<args>` remains a compatibility alias for `skybox agent opencode <args>`. If
the current directory belongs to a known session whose running container has the
matching `skybox.harness` label, it executes inside that container with
`podman exec --interactive [--tty] --workdir <current-canonical-path>`; otherwise
it runs a one-off
`podman run --rm --interactive [--tty]` container (using the session
home/project/session/runtime mounts and exports descriptor for a known project,
or the requested harness's shared config/auth/global-`AGENTS.md` mounts plus the
`/usr/bin/skybox-mcp` shim mount only from any other directory). It works with
every session container stopped or belonging to another harness, creates or
modifies no session record, and never runs a host harness binary or `sudo`.
Arguments after the harness name are passed to the harness CLI unchanged. An
unknown harness is rejected before container or state changes.

### `skybox vm <args>`

Unchanged host-side dispatcher to `/usr/bin/skybox-vm` (or the `SKYBOX_VM`
override), as a human-run tool independent of session containers. The VM
driver still provisions its SSH files for `VM_AGENT_USER` / `VM_AGENT_HOME`
(defaulting to the legacy `opencode-agent` account/home); container-to-VM
bridging is deferred, so on a fresh containerized install set those variables
to a suitable account/home or keep the legacy account if you use `skybox vm`.
See [Disposable test VMs](#disposable-test-vms).

---

## Images, configuration, and tooling

### Configuration file

User configuration is `$XDG_CONFIG_HOME/skybox/config.json` (default
`~/.config/skybox/config.json`). A missing file means defaults. The schema is a
JSON object with only these keys:

- `default_image` — image name used when no project prefix matches (default
  `"default"`);
- `default_harness` — built-in harness used when a session has no `--harness`
  override (default `"opencode"`; built-ins are `opencode` and `pi`);
- `projects` — map from an absolute project-tree path prefix to an image name;
- `images` — user image names mapped to either a prebuilt image reference or a
  Containerfile plus build context. A string reference shorthand is also
  accepted (`"alias": "reference"`).

```json
{
  "default_image": "default",
  "default_harness": "opencode",
  "projects": {
    "/home/you/projects/rust-app": "rust",
    "/home/you/projects": "default"
  },
  "images": {
    "rust": {
      "containerfile": "/home/you/images/rust/Containerfile",
      "context": "/home/you/images/rust"
    },
    "node": {
      "image": "docker.io/library/node:24-bookworm-slim"
    }
  }
}
```

Validation happens before any session state or container is touched. It rejects
unknown fields, unknown `default_harness` names, malformed or reserved image
names (lowercase names using ASCII letters/digits plus `_`, `.`, `-`; `default`
and `pi` are reserved), unknown images referenced by
`default_image`/`projects`, non-absolute paths or paths containing `..`,
non-file/unreadable `containerfile`, non-directory `context`, invalid image
references (empty, leading `-`, whitespace/control characters), and duplicate
project prefixes.

`projects` matching is **component-wise longest absolute path prefix**: a rule
for `/src` matches `/src/app` but not `/src-other`, and a longer `/src/app/sub`
rule overrides `/src`. Image resolution precedence is:

```text
per-session override (`skybox --image <name>`)
  > project-tree selection (`projects` longest prefix)
  > `default_image` (default `"default"`)
```

Harness resolution is separate and independent of images:

```text
per-session override (`skybox --harness <name>`)
  > `default_harness` (default `"opencode"`)
  > `opencode`
```

For a pi-default setup, pair `"default_harness": "pi"` with
`"default_image": "pi"` (or use a project image prefix or `--image pi`).

### Built-in and user images

- **Built-in `default`**: builds from the installed
  `/usr/share/skybox/images/default/Containerfile` with context
  `/usr/share/skybox/images/default/`. It is Arch-based and ships OpenCode,
  `git`, OpenSSH, `gh`, and `ripgrep`; it does **not** contain `skybox-mcp`.
  Local tag: `localhost/skybox/default:<version>` (currently
  `localhost/skybox/default:2.2.0`).
- **Built-in `pi`**: builds from the installed
  `/usr/share/skybox/images/pi/Containerfile` with context
  `/usr/share/skybox/images/pi/`. It is Arch-based with Node.js/npm and a pinned
  `@mariozechner/pi-coding-agent` package (binary `pi`), plus `git`, OpenSSH,
  `gh`, and `ripgrep`; it does **not** contain `skybox-mcp` or host credentials.
  Local tag: `localhost/skybox/pi:<version>` (currently
  `localhost/skybox/pi:2.2.0`).
- **User Containerfile image**: tagged
  `localhost/skybox/<name>:<version>`; built if that tag is absent. The
  Containerfile and context must be absolute paths that exist on the host.
  Containerfiles do **not** need to copy `skybox-mcp` into their context.
- **User prebuilt image**: its reference is used directly and is pulled with
  `podman pull` if absent locally. It does not need `skybox-mcp` baked in.
- **Runtime `skybox-mcp` shim**: every persistent session container and every
  one-off `skybox agent` container gets a read-only single-file bind mount
  from the installed `/usr/bin/skybox-mcp` to `/usr/local/bin/skybox-mcp`.
  The launcher validates that the host file is a regular executable and refuses
  before image preparation or state changes if it is missing, non-executable,
  or a symlink. The packaged binary is statically linked so it works across
  image libcs; no other host `/usr` path is mounted, and it is not a toolchain.
  A copy inside an image at that path would be shadowed by the mount.

Harness and image selection are orthogonal: selecting `--harness pi` does not
change the image. The selected image must provide the selected harness binary;
if launch or an explicit agent command gets a missing-binary failure from
Podman, skybox prints a diagnostic naming the binary and suggesting the matching
built-in image instead of falling back to a host binary.

Preparation is lazy on use. The tag includes the installed product version
(2.2.0 in this release), so a product upgrade naturally builds a fresh image.
Build/pull output is shown; a failure refuses the session with a clear
diagnostic **before** project or session state is created or modified. Images
must not bake in host credentials; the built-in images contain none.

### Tooling rules

- **No host toolchain mounts.** Host `/usr` directories, cargo, node, mise,
  language tool directories, and host homes are not mounted. Each image is
  self-contained; register a user image or Containerfile if you need another
  toolchain. The only host `/usr` mount is the validated single read-only
  `skybox-mcp` shim file described above.
- **No runtime system package installation.** The agent is non-root with all
  capabilities dropped, so installing system packages inside a running session
  is not possible (for example `pacman -S` fails). Package tools into the image
  instead.
- **User-local installs persist.** Install tools under the session home (for
  example `~/.local/bin`) and they survive container stop/kill/removal and
  recreation because `home/` is persistent session state. Histories and caches
  also live there; they stay per-session.
- **Sessions are not automatic-backup targets.** State grows until you run
  `skybox session delete`; there are no quotas or automatic GC in v1.

---

## Capabilities: pull requests and issues

An exported project is editable inside the container but has no GitHub or SSH
authority. `skybox --bridge` starts a **human-owned** `skybox-bridge` on the
host, and the in-container `skybox-mcp` shim (mounted read-only from the host
package at `/usr/local/bin/skybox-mcp`) can reach it through a session
socket for four fixed verbs:

```text
OpenCode in the session container (untrusted agent)
  └─ MCP tools: open_pr(repo, branch, base?, title, body)
                list_issues(repo, state, limit)
                get_issue(repo, number)
                create_issue(repo, title, body)
        │ stdio, JSON-RPC 2.0
        ▼
  skybox-mcp (in container; untrusted transport, no credential, no policy)
        │ Unix socket /run/skybox/bridge.sock
        ▼
  skybox-bridge (on host, your identity)
        │ host-only record allowlist + recorded remote snapshot
        ▼
     gh issue list/view/create (your gh login)
     git push → gh pr create (your SSH + gh login)
```

Two rules keep the boundary intact:

1. **The shim is untrusted transport.** It runs with the agent, contains no
   credential and no policy, and the agent can replace or bypass it. All
   authority and validation live in the host bridge.
2. **The bridge is not a `gh`/`git` passthrough.** It exposes four fixed verbs,
   not `gh_api(args)` or `git(args)`. The agent already has arbitrary execution
   inside the container; the bridge must not lend it arbitrary execution on the
   host.

### What they accept

`repo` is the absolute path of the **session's exported project** as visible in
the container — because the mount is path-identical, that is the project's
canonical host path. It is not a GitHub/Git remote name. A subdirectory of the
exported project is accepted. Session worktrees live in the session data
directory's `worktrees/` (host `$XDG_DATA_HOME/skybox/sessions/<session-id>/worktrees/`,
mounted path-identically inside the container) and are **not** exports: if you
developed in one, pass the exported project as `repo` and the worktree's branch
name as `branch`. The branch is visible through the shared git directory and
need not be checked out in the exported project.

For every verb the host bridge:

1. re-reads the host-only `record.json` fresh on every call and resolves `repo`
   against the recorded canonical exported project(s) — lexical containment plus
   realpath containment, so paths outside, symlink escapes, and worktrees are
   refused (worktree refusals include a hint naming the exported project to pass
   instead);
2. checks the project's `remote.origin.url` against the value `skybox`
   snapshotted on the host into `origins/<export-name>` when the session was
   launched (a host-only file the agent cannot edit), refusing a changed or
   missing remote; the snapshot trusts what your working tree's git config says
   at launch, so review `git remote -v` before launching a repository you do not
   fully trust;
3. rejects more than one `origin` URL, repository-local `url.*` rewrites, and
   remotes that are not GitHub **SSH** remotes (an alias such as
   `github:owner/repo` is fine; HTTPS is not, because a repository-controlled
   credential helper would be another way to execute code as you).

`open_pr` additionally:

4. requires `branch` to exist as a local ref in the exported checkout (a branch
   checked out only in a worktree is fine), start with one of `feat/`, `fix/`,
   `docs/`, `chore/`, `refactor/`, `test/`, `perf/`, `build/`, `ci/`, `style/`,
   and differ from the default branch;
5. refuses a branch that already exists on the remote at a different commit (it
   will not update or force-push someone else's branch);
6. accepts an optional `base`, the branch the PR targets. It must be a valid
   branch name, differ from `branch`, and already exist on the recorded remote
   (probed with `git ls-remote --heads`, never pushed). Without `base`, the
   target is the default branch. Any existing remote branch is allowed as a base
   (no prefix rule): this is how an agent opens a **stacked** PR against a parent
   `feat/` branch;
7. verifies `gh` is authenticated for `github.com` before pushing, pushes with
   argv only — no shell, no force, hooks disabled, no submodule recursion,
   `GIT_TERMINAL_PROMPT=0` — then runs `gh pr create --head <branch> --base
   <base>` with bounded title/body, and returns the PR URL. If an open PR
   already exists for the same head and base, it returns that URL instead of
   creating a duplicate.

The issue verbs use the recorded remote and `gh` (they do not push or run git
writes):

- `list_issues` runs `gh issue list --repo owner/repo --state open|closed|all
  --limit N` and returns `{"issues": [...]}` with number, title, state, url,
  author, labels and createdAt. `state` defaults to `open`; `limit` is 1–100
  and defaults to 30.
- `get_issue` runs `gh issue view <number> --repo owner/repo --comments` and
  returns `{"issue": {...}}`, including the body and comments.
- `create_issue` runs `gh issue create --repo owner/repo --title=… --body-file -`
  and returns `{"url": "https://github.com/…/issues/N"}`. The title is one
  non-blank line; the body is bounded Markdown sent on stdin.

For a stack, push the parent branch first, then call `open_pr` for the child
with `base` set to the parent. GitHub retargets the child onto the parent's base
when the parent branch is deleted after its PR merges; if the parent is
squashed, the child may still need a rebase before review.

### `skybox://exports` MCP resource

The in-container shim also serves one read-only MCP resource, `skybox://exports`.
The launcher passes the session's exported project descriptor in the
`SKYBOX_EXPORTS` environment variable, and the resource returns JSON:

```json
{
  "exports": [
    {
      "name": "my-app",
      "path": "/home/you/projects/my-app",
      "source": "/home/you/projects/my-app"
    }
  ]
}
```

It lists the session's exported project(s), not session worktrees. It reads no
bridge, needs no credential, serves no write verb (D20), and returns an empty
list when no descriptor is present (for example in a standalone `skybox agent`
container). A malformed descriptor is reported as a resource error.

### Enable it

The bridge is opt-in per session: run `skybox --bridge` instead of plain
`skybox`. The launcher starts one bridge per session on the session's host
socket and reuses a healthy one; the bridge runs detached (`setsid --fork`, cwd
`/`, logging to host-only `bridge.log`) and persists until `skybox unmount` or
`skybox session delete` stops it (or the record/socket is removed). Only the
session's runtime directory containing `bridge.sock` is mounted into the
container, read-only at `/run/skybox`; the bridge's record, `origins/`,
`audit.log`, `bridge.log`, and `bridge.pid` stay in `$XDG_STATE_HOME` and are
never mounted.

Capabilities need `gh` authenticated as **you** for `github.com` and an SSH
`origin` remote:

```nu
gh auth login
git remote -v
```

The default shared `opencode.json` (and pi's shared `mcp.json`) already
registers the `skybox` MCP server using `/usr/local/bin/skybox-mcp`. The
equivalent explicit OpenCode command is:

```nu
skybox agent opencode mcp add skybox --global -- /usr/local/bin/skybox-mcp
```

`mcp add` cannot set `codemode`; add `"codemode": false` to the entry in the
shared `opencode.json` if you want direct tool names instead of Code Mode. If
the agent's OpenCode policy is deny-by-default, allow `skybox_*` (for example
`skybox_open_pr`, `skybox_list_issues`, `skybox_get_issue`,
`skybox_create_issue`). That policy is a guardrail; it is not the boundary,
because the agent can reach the bridge socket directly. OpenCode watches its
config and reloads MCP servers, so a running TUI picks up changes without a
restart.

### Lifecycle, revocation, and limits

- **One bridge/socket per session.** `skybox --bridge` starts the bridge once
  and records `bridge` in the host-only record; another terminal reuses it.
  `skybox unmount` stops the bridge, removes `bridge.sock`, the runtime dir, and
  the bridge PID file, and clears `bridge` in the record while keeping session
  state. `skybox session delete` does the same and deletes the session state.
  Killing/removing the container does not delete state or origins; a fresh
  `skybox --bridge` recreates the container and reuses the persistent bridge if
  healthy.
- **Allowlist and remote are revalidated on every call.** The bridge reads
  `record.json` and `origins/<name>` from the host-only state directory on each
  capability call. Removing the record (or unmounting/deleting the session)
  revokes calls immediately; changing the project's `remote.origin.url` after
  launch makes calls refuse until you launch `skybox` again to refresh the
  snapshot. The bridge state directory is never visible in the container.
- **Socket-only exposure.** The runtime dir must be a real directory owned by
  you with no group/other permissions; the socket is `bridge.sock`, mode `0600`;
  the bridge refuses a symlinked socket/state dir and validates paths with
  `O_NOFOLLOW`.
- **Same-uid limitation.** Under `--userns=keep-id`, the in-container process
  has your host uid, so `SO_PEERCRED` reports your uid and **cannot**
  distinguish the sandboxed agent from your own host processes. The bridge does
  not use a distinct-uid peer check; it still validates the fixed verbs, the
  recorded export allowlist, and the recorded remote on every call, and only the
  intended session's socket is exposed. Option C (`--uidmap` + `:idmap`) is
  deferred; reopen it if a distinct-uid boundary is needed.
- **Branch content is not scoped.** The bridge controls the branch name, not the
  commits. Branch protection, required reviews, CI, and secret scoping on the
  remote remain your controls. A pushed branch can trigger CI; on a repository
  that exposes secrets to same-repo `pull_request` runs, that is a path the
  bridge does not fix.
- **The bridge runs with your authority.** A bug in its argument handling is a
  host-side escalation; keep it small, argv-only, shell-free, and limited to the
  four fixed verbs.
- **Optional supervisor hook.** When run manually, `skybox-bridge --socket
  <dir>/bridge.sock --state-dir <dir> [--parent-pid <pid>]` accepts a parent PID
  to exit when that process exits; the launcher starts it without
  `--parent-pid`, so the session-scoped bridge persists until `skybox unmount`
  or `skybox session delete`.

---

## Security model and limitations

- **Boundary:** rootless Podman namespaces + explicit bind mounts + the
  human-owned capability bridge. It is not systemd/OS-user hardening (D1 is
  superseded), and the container is not a hypervisor boundary.
- **Containment:** the container sees only the canonical project, the session
  data directory (path-identical mounts), the shared config/auth layer, the
  read-only global `AGENTS.md`, and the read-only runtime directory containing
  only the bridge socket. It does not see your host home, SSH keys, host
  credentials, or host toolchains. It runs as non-root uid/gid 1000 mapped to
  you, with all Linux capabilities dropped, `no-new-privileges`, a bounded PID
  limit, and a private tmpfs `/tmp`; container root maps to a subordinate uid,
  not host root.
- **`keep-id` fail-open trade-off:** mapping container uid/gid 1000 to the
  invoking host user is what lets the agent edit the project and create files
  owned by you without root. It also means the agent process has your host uid
  outside the container's namespaces: a mistaken host mount or container escape
  lands as the invoking user. Keep the generated mount list limited to the
  paths above; never add host home/SSH/credential/toolchain mounts. Option C
  (`--uidmap` onto a subuid plus `:idmap` mounts) is the deferred hardening path
  for a distinct host uid.
- **Not a hypervisor:** a kernel or unprivileged-user-namespace escape is out of
  scope; rootless at least means it lands as your uid rather than root. Use the
  disposable `vm/` guests for untrusted third-party code.
- **W^X is intentionally off.** The boundary does not enable
  `MemoryDenyWriteExecute` or equivalent writable-executable denial. It is not
  the boundary, the agent already runs code from the project/session mounts, and
  W^X denial breaks V8/WASM, `hk`, and `gdb`. Rationale and evidence: D2 in
  `openspec/changes/archive/0000-baseline/decisions.md`.
- **Egress is open.** The container has normal network access for harness model
  calls and image builds; there is no egress filtering. A prompt-injected agent
  can send anything it can read (including project/session contents and provider
  credentials in the shared auth file) to any reachable destination. Use
  per-session/provider scoping if that matters.
- **The shared agent layer is agent-writable by design.** Config and provider
  auth must stay writable so `skybox agent <harness> auth login` and MCP
  registration persist; global `AGENTS.md` is mounted read-only to prevent a
  session from silently rewriting instructions for future projects. This layer
  lives under your XDG data directory and is never read as host OpenCode/pi
  config, so it is not a host execution path; do not put host credentials in it.
  Pi histories/sessions stay per-session via `PI_CODING_AGENT_SESSION_DIR`.
- **No host tooling / no runtime system installs.** Toolchains come from images;
  the non-root capability-dropped container cannot install system packages at
  runtime. User-local installs live in session `home/` and persist, but are not
  shared across sessions.
- **Path-identical mounts expose host path layout.** Paths inside the container
  are the same absolute paths as on the host, which is what keeps worktree
  metadata valid. A project path symlink inside the project cannot escape the
  mounted roots to expose host files, but paths you deliberately mount are
  visible.
- **Capability trust:** the bridge trusts `remote.origin.url` as of session
  launch, requires a GitHub SSH remote, accepts only the session's recorded
  exported project(s), and never hands the agent a GitHub/SSH credential. The
  same-uid peer limitation above applies.
- **State is never auto-deleted.** Container kill/remove/reboot preserves
  session state, worktrees, histories, and user-local installs. Only explicit
  `skybox session delete` removes them; there is no automatic GC or quota in v1.

---

## Legacy migration and cleanup (pre-container installs)

This section describes the retired pre-container layout (a dedicated
`opencode-agent` OS account, `agent-workspace` group, systemd service,
sidecar/password scaffolding, coding root under `/var/lib/opencode-agent`, and
idmapped per-project mounts). It is historical/legacy information only; none of
that machinery is used by the containerized model.

Upgrading the package over a pre-container install removes the old service
unit, system account, empty group, password/sidecar scaffolding, and tmpfiles
rule, and installs the new containerized binaries and image definitions. It
**never deletes the legacy directory `/var/lib/opencode-agent`**. Old scratch
data under `/var/lib/opencode-agent/coding` is not migrated; old host-side
credentials/config stay in that directory until you migrate or remove them
manually. `pacman -R` also keeps the legacy directory and prints the manual
cleanup instructions.

To migrate old agent configuration and provider auth into the new shared layer
manually (inspect first; merge rather than blindly overwrite if you already have
shared files):

```nu
let data_home = (if "XDG_DATA_HOME" in $env { $env.XDG_DATA_HOME } else { $env.HOME + "/.local/share" })
mkdir $"($data_home)/skybox/agent/config/opencode" $"($data_home)/skybox/agent/opencode"
cp -a /var/lib/opencode-agent/home/.config/opencode/. $"($data_home)/skybox/agent/config/opencode/"
cp -a /var/lib/opencode-agent/home/.local/share/opencode/auth.json $"($data_home)/skybox/agent/opencode/auth.json"
```

That copies the legacy config equivalent of `~/.config/opencode` and the legacy
`auth.json` to the shared agent layer paths used by containers. It does not
migrate legacy scratch data in `/var/lib/opencode-agent/coding`; create new
worktrees in session `worktrees/` instead.

Once you have verified the migrated config/auth works with `skybox`, remove the
legacy directory deliberately:

```nu
sudo rm -rf /var/lib/opencode-agent
```

There is no automatic session garbage collection in v1; delete sessions explicitly
with `skybox session delete [project|id]`. Rootless session containers are
user-scoped, not a system service: list them with:

```nu
podman ps -a --filter 'label=skybox.managed=true'
```

Close them with `skybox unmount` and delete state with `skybox session delete`.
VM data `/var/lib/opencode-vm` and `~/.local/state/opencode-vm` are kept on
package removal as before.

---

## Remove

```nu
sudo pacman -R opencode-skybox
```

Removal deletes the installed binaries and image definitions and runs the
install hook cleanup; it does not delete legacy `/var/lib/opencode-agent` data
and prints the manual cleanup command. Rootless session containers are managed
by you, not a system service, and are not removed by `pacman -R`. Stop and clean
them first if desired:

```nu
skybox list
skybox unmount
skybox session delete
podman ps -a --filter 'label=skybox.managed=true'
```

`skybox unmount` and `skybox session delete` without a target act on the current
project's session; pass a session ID or project path to target another one.
Session/shared data, images in your user's rootless Podman storage, and the
config file are user-owned and remain until you delete them deliberately. For
example, after deleting sessions, remove all skybox XDG data/state (this also
deletes shared login/config) with:

```nu
let data_home = (if "XDG_DATA_HOME" in $env { $env.XDG_DATA_HOME } else { $env.HOME + "/.local/share" })
rm -rf $"($data_home)/skybox"
let state_home = (if "XDG_STATE_HOME" in $env { $env.XDG_STATE_HOME } else { $env.HOME + "/.local/state" })
rm -rf $"($state_home)/skybox"
```

VM data is kept as before: `/var/lib/opencode-vm` (base image, overlays, serial
logs) and `~/.local/state/opencode-vm` (per-run keys, registry, lock). Run
`skybox vm down --all` before removing the package, then clean up deliberately:

```nu
skybox vm down --all
sudo rm -rf /var/lib/opencode-vm
rm -rf $"($env.HOME)/.local/state/opencode-vm"
```

---

## Releasing

The product version is `[workspace.package].version` in the root `Cargo.toml`;
`packaging/PKGBUILD` derives `pkgver` from it and keeps only the Arch-specific
`pkgrel` (D17). A **behavior change** bumps the Cargo version; a **packaging-only**
change bumps `pkgrel`. `mise run release` does the bump and refreshes
`sha256sums` in one step:

```nu
mise run release
mise run release --pkgver 2.2.0
```

`mise run release` refreshes sums and increments `pkgrel`; with `--pkgver X.Y.Z`
it rewrites the workspace version in `Cargo.toml`, refreshes `Cargo.lock`, and
resets `pkgrel` to 1. The task body is `scripts/release`, which uses
`updpkgsums` so checksums stay positionally matched to `source=()`; it updates
`packaging/PKGBUILD` only after makepkg succeeds. `source=()` names
`images/default/Containerfile` and `Containerfile.pi`; makepkg resolves local
sources by basename in the packaging directory, so the tracked
`packaging/Containerfile` and `packaging/Containerfile.pi` symlinks point at
the canonical default and pi definitions respectively and extract to distinct
names in `$srcdir`. Committing and tagging stay manual — the commit message is
the release note.

Built-in and user Containerfile image tags include the installed version
(`localhost/skybox/<name>:2.2.0` in this release), so a product bump naturally
prepares a fresh image on next use. The separate `vm/` crate keeps its own tool
version; it is not the product version. The version rules live in `AGENTS.md`
("Versioning & releases"); why the version lives in Cargo.toml is D4/D17 in
`openspec/changes/archive/0000-baseline/decisions.md`.

---

## Verification

### Fresh-box acceptance checks

Build and install on a fresh Arch box, then check the package and rootless
preflight:

```nu
sudo pacman -U ./opencode-skybox-2.2.0-1-x86_64.pkg.tar.zst
skybox --version
sudo pacman -Ql opencode-skybox | rg 'skybox|images/'
podman info --format '{{.Host.Security.Rootless}}'
```

In a project:

```nu
cd $"($env.HOME)/projects/my-app"
skybox
skybox list
podman ps -a --filter 'label=skybox.managed=true'
```

Use the session/container name from `skybox list` (for example
`skybox-my-app-0123456789ab`) to inspect the container; verify path-identical
mounts, `HOME`, dropped capabilities, and no host home/SSH/toolchain mounts:

```nu
podman inspect --format '{{json .Config.Labels}}' skybox-my-app-0123456789ab
podman inspect --format '{{json .Mounts}}' skybox-my-app-0123456789ab
podman exec skybox-my-app-0123456789ab pwd
podman exec skybox-my-app-0123456789ab sh -lc 'echo $HOME; ls -A "$HOME"'
podman exec skybox-my-app-0123456789ab test -x /usr/local/bin/skybox-mcp
podman exec skybox-my-app-0123456789ab touch /home/you/projects/my-app/probe
stat -c '%u:%g %n' /home/you/projects/my-app/probe
```

The mounts should show `/usr/bin/skybox-mcp` at
`/usr/local/bin/skybox-mcp` read-only and no host `/usr` directory or toolchain
mounts; `file /usr/bin/skybox-mcp` should report a statically linked executable.

Check session paths, shared layer, and bridge exposure:

```nu
skybox list
ls $"($env.HOME)/.local/share/skybox/agent/config/opencode"
ls $"($env.HOME)/.local/state/skybox/sessions"
podman exec skybox-my-app-0123456789ab ls -l /run/skybox
```

For a bridged session, run `skybox --bridge`, verify the host-only
`origins/<name>`, `record.json`, `audit.log`, and `bridge.log` exist under
`$XDG_STATE_HOME/skybox/sessions/<session-id>/`, that only `bridge.sock` appears
under `/run/skybox` inside the container, and that `skybox unmount` or
`skybox session delete` stops the bridge and refuses later capability calls.
The full containerized checklist (including image override/user images,
runtime package refusal, user-local persistence, same-uid limitation,
`skybox://exports`, and upgrade/migration) lives in
`openspec/changes/acceptance-pass/tasks.md` and
`openspec/changes/containerized-skybox/tasks.md` section 8.

### Development tasks

The source-tree acceptance and test helpers are mise tasks (`mise tasks` lists
them):

```nu
mise run test
mise run test-vm
mise run test-container
mise run check-egress
```

- `mise run test` — `cargo test --workspace` (unit tests plus the
  fake-Podman CLI integration tests).
- `mise run test-vm` — `cargo test --manifest-path vm/Cargo.toml`.
- `mise run test-container` — `cargo test -p skybox-cli --test
  container_sessions` (fake-Podman session lifecycle, mounts, config/images,
  CLI, preflight, and bridge opt-in integration tests).
- `mise run check-egress` — asserts D14: only `skybox-bridge` links
  `skybox-egress`; `skybox-mcp` and `skybox-policy` contain no process/network
  I/O, and `skybox-cli` has no remote egress stack.

The fake-Podman suite supplies a fake executable through the `SKYBOX_MCP`
developer/test override (default `/usr/bin/skybox-mcp`). The default test
fixture creates it in the fake `bin/` directory alongside `podman` and
`skybox-bridge`; it is not user configuration.

Live Podman and VM acceptance requires a real host with working unprivileged
user namespaces, subuid/subgid, and (for VMs) `/dev/kvm`; it is recorded in the
acceptance checklists rather than in fake-Podman tests.

---

## Disposable test VMs

For work that wants a machine of its own — Docker/Podman, system packages, an
opaque build script — the host can boot one or more disposable Debian guests:

```nu
sudo pacman -S --needed libvirt qemu-base qemu-img cloud-image-utils passt
skybox vm up
skybox vm up --id build2
skybox vm list
```

`skybox vm` dispatch is unchanged: `skybox vm up`, `down`, and `list` exec
`/usr/bin/skybox-vm`, a separate Cargo binary the package installs on x86_64,
independent of session containers. The lifecycle commands print `[n/N]` stage
headers, so a slow or failed step is named. Each `up` creates a per-run ed25519
key, bakes the public half into a cloud-init seed, and defines a libvirt domain
(`qemu:///system`, KVM, 4G, ssh forwarded to the first free loopback port from
4097) booting a pinned Debian 13 cloud image. QEMU runs as libvirt's own
`libvirt-qemu` account, so there is no extra user to create and no `kvm` group
change. It then installs that key plus a `Host vm-<id>` block into the SSH
config; `Host vm` is a convenience alias for the newest guest. You can run
`ssh vm-<id>`, copy work in with `rsync -az -e ssh ./ vm-<id>:/srv/ws/`, and
test there. `skybox vm down <id>` powers that guest off, undefines the domain,
and removes its run dir and key; `skybox vm down --all` stops every guest it can
find. With exactly one run, plain `skybox vm down` still works.

This does not change the skybox boundary: each guest has no host filesystem, no
host credentials, and its own per-run key that dies with it. It is a test box,
not a network jail — guest egress is open for `apt`/Docker. Inside a session
container the sandbox has no `/dev/kvm` and no host sudo, so `skybox vm up`/`down`
are human steps on the host. The VM subsystem is otherwise unchanged and still
uses `VM_AGENT_USER`/`VM_AGENT_HOME` (see `vm/README.md`) for its SSH
provisioning; set those on a fresh containerized install if you use `skybox vm`.
Build layout and failure notes: `vm/README.md`.

For development, `mise run vm:build` builds `vm/target/release/vm` and
`mise run vm:up` runs that binary directly. Point the dispatcher at a dev build
with `with-env { SKYBOX_VM: './vm/target/release/vm' } { skybox vm up }`.

---

## Where the design lives

| Path | Contents |
|---|---|
| `openspec/config.yaml` | planning context and artifact rules |
| `openspec/specs/` | current behavior contract (requirements and scenarios) |
| `openspec/changes/` | open changes (unimplemented specs) and archived history |
| `openspec/changes/containerized-skybox/` | containerized session/image/bridge design, delta specs, and implementation decisions |
| `openspec/changes/runtime-skybox-mcp-mount/` | runtime `skybox-mcp` bind-mount design, delta specs, and verification tasks |
| `openspec/changes/archive/0000-baseline/` | historical `Dn` decision records, architecture map, and security assessment |
| `AGENTS.md` | conventions and invariants for anyone (or anything) changing this repo |

`Dn` citations in this manual refer to the historical decision records in
`openspec/changes/archive/0000-baseline/decisions.md`; new design decisions and
rejected alternatives are recorded in each change's `design.md`. D1 (OS-user +
idmapped mount boundary), D3/D5/D13 (coding root and target naming), and parts of
D6/D12/D16/D19/D20/D23 are superseded or narrowed by the containerized change;
D2 (no W^X denial), D8/D11/D15/D18 (VMs), D14 (egress crate split), D17 (version
source), and D21/D22 (fixed verbs and PR base behavior) still stand.
