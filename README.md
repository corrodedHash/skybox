# opencode-skybox

Run OpenCode and its MCP children in one **rootless Podman container per project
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
other project, and OpenCode permission rules are a guardrail rather than a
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
- **one opt-in, human-owned capability bridge per session** for the five fixed
  GitHub verbs (`open_pr`, `edit_pr`, `list_issues`, `get_issue`, `create_issue`).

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
- Host **OpenCode** (`opencode` on `PATH`) for the TUI client. The Arch package
  depends on `opencode`; the Nix wrapper includes `opencode` in its `PATH`.
  Agent execution and provider credentials stay in the container server.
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

The built-in `default` image is Arch-based (base profile `arch-1`) and includes
OpenCode, `git`, OpenSSH, `gh`, and `ripgrep`; the credential-free `skybox-mcp`
shim is not baked into images but bind-mounted read-only from the installed
`skybox-mcp` (`$prefix/bin/skybox-mcp`, default `/usr/bin/skybox-mcp`) into every
container. Custom images can extend the `arch-1` base profile instead of
repeating the agent recipe, or be defined as conventional image directories;
toolchains belong in images. See
[Images, configuration, and tooling](#images-configuration-and-tooling).

---

## Install and upgrade

The Arch package installs under `/usr`, the default install prefix and Arch
package layout. Source builds and distributions that install elsewhere can set
`SKYBOX_PREFIX` at build time: the compiled binary then resolves companion
binaries under `$prefix/bin` and built-in image definitions under
`$prefix/share/skybox/images`, where `$prefix` is that compiled install prefix
(`/usr` when `SKYBOX_PREFIX` is unset or empty). In the rest of this manual,
`$prefix` means this compiled prefix. `packaging/PKGBUILD` always installs
under `/usr`; leave `SKYBOX_PREFIX` unset or empty when building that package.

```nu
sudo pacman -U ./opencode-skybox-2.2.0-1-x86_64.pkg.tar.zst
```

- `/usr/bin/skybox`, `/usr/bin/skybox-bridge`, a statically linked
  `/usr/bin/skybox-mcp`, and on x86_64 `/usr/bin/skybox-vm`.
- Built-in base-profile definition at
  `/usr/share/skybox/images/bases/arch-1/Containerfile` and the default image
  definition at `/usr/share/skybox/images/default/Containerfile`. No
  `skybox-mcp` copy is installed in any image context: the launcher mounts
  `/usr/bin/skybox-mcp` read-only at `/usr/local/bin/skybox-mcp` in every
  container.
- It depends on `opencode`, `podman`, `shadow`, `libcap`, and `git` (with
  optional `github-cli`/`openssh` and VM optdepends). There is **no** system service,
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

### NixOS

The repository is a Nix flake with a `skybox` package (`packages.<system>.skybox`
and `default`, plus `skybox-mcp`) for `x86_64-linux` and `aarch64-linux`, and a
NixOS module (`nixosModules.default`, alias `nixosModules.skybox`). The Nix
package derives its version from the root `Cargo.toml` (the version is not
duplicated), compiles the store output into the launcher as `SKYBOX_PREFIX`, and
installs regular files under `$out`: `bin/skybox`, `bin/skybox-bridge`, a
statically linked `bin/skybox-mcp`, the built-in image definitions under
`share/skybox/images/{default,bases/arch-1}/Containerfile`, and on x86_64
`bin/skybox-vm` (`skybox vm` is omitted on aarch64). The `skybox` wrapper only
prepends `/run/wrappers/bin` and `opencode`/`podman`/`git`/`util-linux`/`libcap`
to `PATH`; it sets no `SKYBOX_*` path overrides because the compiled prefix
already resolves the installed binaries and image definitions.

Use the flake from a NixOS configuration:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    skybox.url = "github:corrodedHash/skybox";
  };

  outputs = { nixpkgs, skybox, ... }: {
    nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        skybox.nixosModules.default
        ./configuration.nix
      ];
    };
  };
}
```

In `configuration.nix`, enable the module and declare the user's subordinate UID
and GID ranges (required for rootless Podman):

```nix
{ ... }: {
  programs.skybox.enable = true;

  users.users.you = {
    subUidRanges = [ { startUid = 100000; count = 65536; } ];
    subGidRanges = [ { startGid = 100000; count = 65536; } ];
  };
}
```

The module installs `programs.skybox.package` (defaulting to the flake package)
into `environment.systemPackages` and sets `virtualisation.podman.enable =
lib.mkDefault true`. It creates no system services, accounts, groups, or
`security.wrappers` entries; NixOS's shadow/podman setup owns the
`newuidmap`/`newgidmap` wrappers, and subordinate ranges remain declarative
per user. Build the package directly from a checkout with:

```nu
nix flake check
nix build .#skybox
nix build .#skybox-mcp
```

`skybox vm` is x86_64-only and opt-in: install libvirt, QEMU,
cloud-image-utils, and passt. It keeps host-only state under
`$XDG_STATE_HOME/skybox/vm` and host-side SSH material under
`$XDG_DATA_HOME/skybox/vm/ssh`, stages a per-session copy into each session
runtime directory for use inside the session container, and never touches the
host's `~/.ssh/config` (see `vm/README.md`); no legacy `opencode-agent` account
is created or required.

---

## Quick start

In a project directory:

```nu
cd $"($env.HOME)/projects/my-app"
skybox
```

On the first launch, `skybox`:

1. validates `$XDG_CONFIG_HOME/skybox/config.json` (default
   `~/.config/skybox/config.json`), resolves the session image, and verifies
   host `opencode` is available;
2. runs the rootless Podman preflight;
3. prepares the selected image (invoking `podman build` for local built-in,
   base-profile, and user Containerfile images, or pulling a registered prebuilt
   image when absent) — a failure refuses the session without changing project
   or session state;
4. creates the host-only session record and per-session XDG directories, and
   initializes the shared agent layer;
5. starts or reuses the detached session container `skybox-<session-id>` with
   one loopback-only published port and starts/ensures the explicit in-container
   `opencode serve` process; and
6. runs the host OpenCode TUI as a child attached to that server with
   `opencode --server http://127.0.0.1:<host-port>` and `OPENCODE_PASSWORD` from
   host-only session state.

`skybox` stays the terminal's foreground process-group leader with its working
directory in the host project (so terminal features that track the foreground
process cwd stay on the host path). The host TUI is a thin client; the agent,
tools, shared config, and provider credentials run inside the container at the
path-identical project path. The in-container `opencode serve` process is
managed explicitly per session; OpenCode's background-service `service.json` is
not used.

Use `skybox --help` for usage and `skybox --version` for the product version. A
second terminal in the same project runs `skybox` and attaches to the same
running container. If the container was stopped, `skybox` starts it; if it was
killed or removed (or the host rebooted), `skybox` recreates it from the same
state.

`skybox` accepts only its own leading flags and **never forwards OpenCode flags
implicitly**:

```text
skybox [--bridge] [--image <name>]    start or attach this project's session
skybox list                            list sessions
skybox unmount [project|id]            close a session, keep its state
skybox session delete [project|id]     delete a session's container and state
skybox config get|set|unset [--global] <setting> [<value>]
                                       inspect or update logical configuration settings
skybox allow-pr <number> [project]     let the agent update a PR the bridge did not open
skybox allow-pr --list                 list explicit pull-request grants
skybox allow-pr --remove <number> [project]
                                       revoke a grant
skybox provenance --list [project]     list bridge-opened PRs and pushed branches
skybox provenance --remove pr <number> [project]
skybox provenance --remove branch <branch> [project]
                                       revoke an implicit provenance record
skybox serve [--bridge] [--image <name>]
                                       ensure the session server and print endpoint/password
skybox opencode <...>                  run the agent-side OpenCode CLI
skybox vm <...>                        manage the disposable test VM
```

For provider login, MCP registration, and other agent-side OpenCode commands,
use the explicit agent-side CLI (it reuses a running session container or
falls back to a one-off container; it never runs host `opencode` or `sudo`):

```nu
skybox opencode auth login
skybox opencode mcp list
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
| Shared agent layer | `$XDG_DATA_HOME/skybox/agent/` (default `~/.local/share/skybox/agent/`) | `config/opencode/` mounted read-only at `<session-home>/.config/opencode` (including global `AGENTS.md`; edit on the host), and `opencode/auth.json` mounted writable at `<session-home>/.local/share/opencode/auth.json`. |
| Host-only session state | `$XDG_STATE_HOME/skybox/sessions/<session-id>/` (default `~/.local/state/skybox/sessions/<session-id>/`) | **Never mounted.** Holds `record.json`, `server.json`, `server.env` (OpenCode server endpoint/password), `origins/<export-name>`, `audit.log`, `bridge.log`, and `bridge.pid` (mode `0700` directory; files `0600`). |
| Capability provenance and grants | `$XDG_STATE_HOME/skybox/{push,pr,allow}/` (default `~/.local/state/skybox/{push,pr,allow}/`) | **Never mounted.** Human-owned records of pushed commits and opened PRs, plus explicit `skybox allow-pr` grants (`0700` directories; `0600` files). Repository-scoped and preserved across `skybox session delete`. |
| Runtime session dir | `$XDG_RUNTIME_DIR/skybox/sessions/<session-id>/` | Mounted read-only at `/run/skybox`; contains `bridge.sock` and, once `skybox vm up` has staged them for this session, the `vm/` SSH snapshot (`config`, per-run key/`known_hosts`). Removed on unmount/delete. If `XDG_RUNTIME_DIR` is unset, falls back to `/run/user/<euid>` when that directory exists, then a per-user temp dir. |
| User config | `$XDG_CONFIG_HOME/skybox/config.json` (default `~/.config/skybox/config.json`) | Image and project selection; validated before state changes. |

The shared agent layer is intentionally separate from per-session state: login
and host-edited OpenCode configuration/MCP registration/global instructions are
shared across projects, while histories, caches, and user-local installs stay
in each session's `home/`. The in-container OpenCode server reads the shared
`config/opencode/` directory (including global `AGENTS.md`), which is mounted
read-only inside containers and edited on the host; shared provider auth stays
writable so `skybox opencode auth login` persists. The host TUI client does not
use the shared container config for execution. Project `AGENTS.md` files stay
in the project tree.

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
  "container_name": "skybox-my-app-0123456789ab",
  "bridge": null
}
```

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
  `skybox.config=<mount/env fingerprint>`, `skybox.project=<canonical-project-path>`;
- `--userns=keep-id:uid=1000,gid=1000` — image non-root uid/gid 1000 maps to
  your invoking user; container root maps to a subordinate uid;
- `--user 1000:1000` — explicitly non-root even if a user image defaults to
  root; `--pull=never` — run only the image prepared above;
- `--cap-drop=all`, `--security-opt=no-new-privileges`, `--pids-limit=2048`;
- `--tmpfs /tmp:rw,nosuid,nodev,size=1g` — private, ephemeral `/tmp`;
- `--publish 127.0.0.1:<host-port>:4096` — exactly one loopback-only port for
  the managed in-container OpenCode server (no wildcard bind, host networking,
  LAN exposure, or additional published ports); one-off `skybox opencode`
  containers publish none;
- no `--uidmap` or `:idmap` mounts in v1.

The complete bind-mount list is:

| Host source | Container target | Mode |
|---|---|---|
| canonical project directory | same absolute path | `rw` |
| session data directory `<session-dir>` | same absolute path | `rw` |
| shared `config/opencode/` | `<session-home>/.config/opencode` | `ro` |
| shared `opencode/auth.json` | `<session-home>/.local/share/opencode/auth.json` | `rw` |
| `$prefix/bin/skybox-mcp` | `/usr/local/bin/skybox-mcp` | `ro` |
| session runtime dir `<runtime-dir>` | `/run/skybox` | `ro` (`bridge.sock`, plus the per-session staged `vm/` SSH snapshot when VMs are used) |

The container gets `HOME=<session-dir>/home`, `PWD=<project>`, XDG bases inside
the session home, `SKYBOX_BRIDGE_SOCKET=/run/skybox/bridge.sock`, and
`SKYBOX_EXPORTS=<launcher descriptor JSON>`. It gets **no** host home, host
SSH keys or credentials, `/usr` directory, cargo/node/mise, or other host
toolchain mounts; the only SSH material inside is the session's own staged
disposable-VM snapshot under `/run/skybox/vm`, never the host VM SSH tree or
`~/.ssh`. The single file `$prefix/bin/skybox-mcp` (default `/usr/bin/skybox-mcp`) is
the only packaged binary mounted from a system prefix: it is validated as a
regular executable before image/state changes and mounted read-only at
`/usr/local/bin/skybox-mcp` for persistent and one-off containers alike.
Container networking/egress is open (there is no egress filter); session
containers additionally map only the configured VM loopback port range through
rootless pasta `-T`, and publish only the single loopback server port above.

The persistent container runs `sleep infinity` detached and hosts the managed
server:

```text
podman exec --detach --env-file <state-dir>/server.env --workdir <project> \
  skybox-<session-id> sh -c 'echo $$ > /tmp/.skybox-opencode-server.pid && \
  exec opencode serve --hostname 0.0.0.0 --port 4096'
```

The password lives only in host-only `server.json`/`server.env` (mode `0600`);
it is supplied to the server via `--env-file` and to the host TUI via
`OPENCODE_PASSWORD`, never in container labels, mounts, `record.json`, or podman
argv. Readiness is checked through the in-container
`opencode session list --server http://127.0.0.1:4096` CLI. The host chat command
is a child of `skybox`:

```text
opencode --server http://127.0.0.1:<host-port>
```

`skybox` keeps its own cwd in the host project and stays the foreground
process-group leader while the host TUI runs. On the next launch, a matching
running container is reused (a healthy server is not restarted); a matching
stopped container is started; a container whose
session/image/image_ref/config/project labels do not match (for example after an
image change, XDG path change, server port change, or a manual `podman rm`) is
removed and recreated. The container writable layer is
disposable; the project, session data, and host-only state stay outside it.

### Shared agent configuration and first-time setup

The first launch initializes the shared layer under
`$XDG_DATA_HOME/skybox/agent/` if files are missing; existing files are never
overwritten and symlinks are rejected:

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

- `opencode/auth.json` — provider authentication, initially `{}`, mounted
  writable so logins persist;
- `config/opencode/AGENTS.md` — global instructions for every session. The
  entire shared `config/opencode/` directory (including this file, OpenCode
  config/MCP registration, and shared agent/command/skill definitions) is
  mounted read-only inside containers. Edit it on the host. Project `AGENTS.md`
  files remain in their project trees.

Provider login (run from any directory; it does not require a running session
container):

```nu
skybox opencode auth login
```

`skybox opencode <args>` runs the agent-side OpenCode CLI (`opencode <args>`,
or `opencode --help` with no args) using the effective image and the shared
agent configuration. For server-backed commands (except `service` and `serve`,
which reject the global flag), it adds `--standalone` so the read-only shared
config never needs OpenCode's background-service `service.json`. When the
current directory belongs to a known session whose matching container is
running, it runs `podman exec --interactive [--tty] --workdir
<current-canonical-path> <container> opencode <args>` in that container.
Otherwise it runs a one-off container (`podman run --rm --interactive`, plus
`--tty` when stdin/stdout are terminals). It never uses host `opencode` or
`sudo`; host `opencode` is used only by plain `skybox` as the TUI client.

- From a known session project (including a subdirectory) with no matching
  running container: the one-off container uses the session home, mounts the
  project and session data path-identically, exposes the session runtime dir
  read-only, and passes the session exports descriptor.
- From any other directory: the one-off container uses only the shared
  config/auth mounts, the read-only `skybox-mcp` shim mount,
  `HOME=/home/agent`, and no project/session mounts.

MCP registration is already in the default `opencode.json`. Because the shared
config directory is mounted read-only inside containers, edit
`$XDG_DATA_HOME/skybox/agent/config/opencode/opencode.json` (and shared
agent/command/skill files) on the host; `skybox opencode mcp add` cannot persist
changes from a container, while read-only commands such as `mcp list` still
work:

```nu
skybox opencode mcp list
```

If you want direct tool names rather than Code Mode, add `"codemode": false` to
the `skybox` server entry in the shared `opencode.json` on the host. Shared
provider login stays writable so `skybox opencode auth login` persists across
sessions; the shared config directory and global `AGENTS.md` are read-only in
containers so a session cannot silently rewrite instructions or agent
definitions for future projects. They configure the in-container server; the
host `opencode` TUI client is a thin `--server` client and does not use them
for execution. Your human `~/.config/opencode` is never mounted into the
container or used as the server config.

---

## CLI reference

```text
skybox [--bridge] [--image <name>] [--verbose]
skybox list
skybox unmount [project|id]
skybox session delete [project|id]
skybox config get|set|unset [--global] <setting> [<value>]
skybox allow-pr <number> [project]
skybox allow-pr --list [project]
skybox allow-pr --remove <number> [project]
skybox provenance --list [project]
skybox provenance --remove pr <number> [project]
skybox provenance --remove branch <branch> [project]
skybox serve [--bridge] [--image <name>]
skybox opencode <...>
skybox vm <...>
skybox --help | -h
skybox --version | -V
```

### Plain `skybox`

Starts or attaches the current canonical project's session, ensures its
explicit in-container OpenCode server, optionally starts its capability bridge
and uses a per-session image override, then launches the required host OpenCode
TUI as `opencode --server http://127.0.0.1:<host-port>` with
`OPENCODE_PASSWORD` in the child environment. `skybox --help` and
`skybox --version` are skybox's own help and version (the latter prints
`skybox <version>`). `--unmount` is retired and refused with the
`skybox unmount [project]` hint (exit code 2). Unknown flags/subcommands are
rejected with the `skybox opencode` hint rather than forwarded to OpenCode. If
host `opencode` is missing or not executable, skybox refuses before preparing
images, changing session state, or starting containers.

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
- **`--verbose`** (also `-v`; or `SKYBOX_VERBOSE=1` for any command including
  `skybox opencode ...`) — stream the full `podman build`/`podman pull` output
  instead of concise status lines. Without it, image preparation captures
  Podman output and prints one `✔`/`✖` status line per build or pull (label,
  tag/reference, elapsed time); a failure replays the full captured output
  before the existing error line. Image build/pull status lines go to stderr.

Output adapts to the terminal: on an interactive terminal stages show a live
spinner and colored `✔`/`✖` results on a single overwritten line. `NO_COLOR`
(non-empty), `TERM=dumb`, or non-terminal output fall back to plain text with no
ANSI escapes, no spinner animation, and no carriage returns; `SKYBOX_VERBOSE`
and `--verbose` still work in plain mode.

```nu
skybox --verbose
$env.SKYBOX_VERBOSE = "1"
skybox opencode auth login
with-env { NO_COLOR: "1" } { skybox vm up }
```

### `skybox serve [--bridge] [--image <name>]`

Ensures the current project's session container and explicit OpenCode server
like plain `skybox`, optionally starts the bridge and stores an image override,
and prints the loopback endpoint, password, and host client hint:

```text
OpenCode server: http://127.0.0.1:<host-port>
Password: <password>
Host client: OPENCODE_PASSWORD=<password> opencode --server http://127.0.0.1:<host-port>
```

It does not launch the TUI and does not invoke host `opencode`. Repeated calls
while the server is healthy print the same details without recreating the
container or restarting the server. Arguments other than `--bridge` and
`--image <name>` are rejected before changing state. The endpoint/password live
only in host-only `server.json`/`server.env` and are removed by `skybox unmount`
or `skybox session delete`.

### `skybox list`

Prints known sessions from the host-only state records as columns:

```text
PROJECT  SESSION  IMAGE  STATE
```

`STATE` is `running` or `stopped` (or `stopped` if Podman is unavailable). With
no sessions it prints `skybox: no sessions`. It works without a running
container and ends with a `close one: skybox unmount <project|id>` hint.

### `skybox unmount [project|id]`

Closes a session **without deleting its state**: stops and removes its container
and bridge, removes `server.json`/`server.env` and the runtime socket
directory, and clears `bridge` in the record. Session data (`home/`,
`worktrees/`) and host-only state (record, origins, audit/logs) remain, so
running `skybox` again recreates the container and server endpoint with the same
history, caches, and worktrees.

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

### `skybox allow-pr <number> [project]`

Records an explicit grant for one pull request in the repository recorded from
the resolved session's origin snapshot. `--list` shows grants (`owner/repo#N`),
optionally filtered by the resolved project's repository; `--remove <number>
[project]` revokes one. Without a project, the current directory/session is
used; target resolution (session id, project path, subdirectory, unambiguous
basename) matches `skybox unmount`. Unknown/ambiguous targets, malformed
numbers, or missing session/origin records exit non-zero without changing a
grant. The grant is durable and repository-scoped, not tied to a session or
bridge process; it permits `edit_pr` and non-force fast-forward pushes to that
PR's head branch, including a head branch without an agent prefix. It never
permits a force-push or a push to the default branch. The command needs no
running container or bridge; it works after a prior `skybox` launch recorded
the session and origin snapshot.

### `skybox provenance [--list | --remove]`

Shows and revokes the **implicit provenance** the bridge records when it acts:
the pull requests it opened (`pr/`, which `edit_pr` may update) and the
branches it last pushed (`push/`, which `open_pr` may fast-forward). Unlike
`skybox allow-pr`, these are not explicit grants; they live in the same
human-owned state tree under `$XDG_STATE_HOME/skybox/{pr,push}/` and are never
visible to the agent.

`skybox provenance --list [project]` prints two aligned tables, one for
recorded pull requests (`OWNER`, `REPO`, `PR`, `HEAD`) and one for recorded
pushed branches (`OWNER`, `REPO`, `BRANCH`, `SHA`), or `(none)` for an empty
section. With a project, both tables are filtered to that project's recorded
repository; without one, all recorded repositories are shown.

`skybox provenance --remove pr <number> [project]` deletes a recorded
pull-request entry, and `skybox provenance --remove branch <branch> [project]`
deletes a recorded pushed-branch entry. An explicit project is authoritative;
without one, the current session/project is used, and if no session matches,
the unique matching record is removed across all repositories. No match prints
a message and succeeds; ambiguous matches refuse non-zero without changing
anything and list the candidate repositories. Malformed numbers or branch
names and unknown arguments exit with code 2. Removing a record revokes the
implicit authority it carried (a later `edit_pr` or `open_pr` may refuse);
explicit `skybox allow-pr` grants are separate and must be revoked with
`skybox allow-pr --remove`.

```nu
skybox provenance --list
skybox provenance --remove pr 12
skybox provenance --remove branch feat/thing
```

### `skybox opencode <args>`

Runs `opencode <args>` in a container context (see
[Shared agent configuration and first-time setup](#shared-agent-configuration-and-first-time-setup)).
If the current directory belongs to a known session whose matching container is
running, it executes inside that container with
`podman exec --interactive [--tty] --workdir <current-canonical-path>`; otherwise
it runs a one-off
`podman run --rm --interactive [--tty]` container (using the session
home/project/session/runtime mounts and exports descriptor for a known project,
or the shared config/auth mounts plus the installed `skybox-mcp` shim mount only
from any other directory). Server-backed commands receive `--standalone`
(exceptions: `service`/`serve` and explicit `--server`/`--standalone`), so a
fresh read-only shared config never needs `service.json`. It works with every
session container stopped, creates or modifies no session record, and never
runs host `opencode` or `sudo`. Arguments after `opencode` are otherwise passed
to OpenCode unchanged.

### `skybox vm <args>`

Unchanged host-side dispatcher to `$prefix/bin/skybox-vm` (default
`/usr/bin/skybox-vm`, or the `SKYBOX_VM` override), as a human-run tool
independent of session containers. The VM driver keeps host-only state under
`$XDG_STATE_HOME/skybox/vm` (per-run original keys, registry, lock, last-id)
and SSH material (copied per-run keys, `known_hosts`, status, host- and
container-facing configs) under `$XDG_DATA_HOME/skybox/vm/ssh`. Each session
container gets its own staged copy under `<session-runtime-dir>/vm`, exposed
read-only at `/run/skybox/vm`, and includes `/run/skybox/vm/config` from the
session home's `~/.ssh/config`; the human host `~/.ssh/config` is never written
or included from. Session containers map only the configured VM loopback port
range via rootless pasta `-T` (`VM_SSH_PORT`..`VM_SSH_PORT_MAX`, default
`4097..4197`), while the guest forward stays on host loopback and is not
exposed to the LAN. `VM_STATE` remains the state override; `VM_AGENT_USER` and
`VM_AGENT_HOME` are retired and VM SSH files are owned by the invoking user.
See [Disposable test VMs](#disposable-test-vms).

---

## Images, configuration, and tooling

### Configuration file

User configuration is `$XDG_CONFIG_HOME/skybox/config.json` (default
`~/.config/skybox/config.json`). A missing file means defaults. The schema is a
JSON object with only these keys:

- `default_image` — image name used when no project prefix matches (default
  `"default"`);
- `projects` — map from an absolute project-tree path prefix to an image name;
- `images` — user image names mapped to either a prebuilt image reference or a
  Containerfile plus build context. A string reference shorthand is also
  accepted (`"alias": "reference"`).

```json
{
  "default_image": "default",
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
unknown fields, malformed or reserved image names (lowercase names using ASCII
letters/digits plus `_`, `.`, `-`; `default` is reserved),
unknown images referenced by `default_image`/`projects`, non-absolute paths or
paths containing `..`, non-file/unreadable `containerfile`, non-directory
`context`, invalid image references (empty, leading `-`, whitespace/control
characters), and duplicate project prefixes.

In addition to `config.json` `images`, user images are discovered under
`$XDG_CONFIG_HOME/skybox/images/` (default `~/.config/skybox/images/`). Each
immediate directory is an image named after the directory, with
`<name>/Containerfile` as its definition and the directory itself as its build
context:

```text
~/.config/skybox/images/
  rust/
    Containerfile
    config.toml
```

Discovery is strict: when the images directory exists, every entry in it must
be a directory with a valid, non-reserved image name containing a readable
regular `Containerfile`. Stray files, invalid directory names, and directories
without a `Containerfile` are configuration errors. A name defined both in
`config.json` `images` and as a discovered directory is rejected rather than
overridden. `config.json` may omit `images` entirely and reference discovered
names from `default_image`/`projects`.

`projects` matching is **component-wise longest absolute path prefix**: a rule
for `/src` matches `/src/app` but not `/src-other`, and a longer `/src/app/sub`
rule overrides `/src`. Image resolution precedence is:

```text
per-session override (`skybox --image <name>`)
  > project-tree selection (`projects` longest prefix)
  > `default_image` (default `"default"`)
```

### Changing configuration (`skybox config`)

`skybox config get|set|unset [--global] <setting> [<value>]` reads and edits
logical settings in `config.json`; `--global` may appear before or after the
verb. `image` is the current logical setting and supports both scopes:

- **Project scope (default):** `get` reports the image selected for the current
  project tree by the longest-prefix rule, falling back to the global default;
  `set` writes the canonical absolute project path under `projects`; `unset`
  removes only that exact project entry (revealing any inherited prefix rule or
  the global default) and refuses when no exact entry exists.
- **Global scope (`--global`):** `get` reports `default_image` or the built-in
  `default`; `set` writes `default_image`; `unset` removes it and refuses when
  it is not explicitly configured.

Project-scope commands require the current directory to be a valid,
non-protected project path. Config updates load the existing JSON or start
empty, mutate only the targeted value, validate the complete candidate with the
session-launch rules (including unknown image names and image definitions), and
replace the file atomically via a temporary file in the same directory.
Existing symlinked regular files are resolved and updated at their target;
non-regular config paths are refused. Failed commands leave the file untouched,
and a missing config file is created only after a successful update. Config
commands never run Podman or create, change, or remove session records,
containers, or state directories. An existing session's `--image` override
still takes precedence; project-scope `set`/`unset` prints an informational
stderr note when the current project has such an override and leaves the record
and container unchanged.

```nu
skybox config get image                    # effective image for this project
skybox config set image rust-mise          # set this project's exact image
skybox config unset image                  # remove this project's exact entry
skybox config get --global image           # configured default or "default"
skybox config set --global image rust-mise # set default_image
skybox config unset --global image         # restore built-in default
```

### Built-in and user images

- **Base profile `arch-1`**: installed at
  `$prefix/share/skybox/images/bases/arch-1/Containerfile`, built with local tag
  `localhost/skybox-base/arch-1:<version>`. It is Arch-based and carries the
  invariant agent recipe: `git`, OpenSSH, OpenCode, uid/gid 1000 agent user,
  and the `/home/agent` config/auth placeholders for standalone
  `skybox opencode` containers. It leaves the build-time user as root so
  extending Containerfiles can install toolchains, and it does not bake
  `skybox-mcp`.
- **Built-in `default`**: extends `arch-1` and adds `github-cli` and `ripgrep`.
  Its definition is `$prefix/share/skybox/images/default/Containerfile`; local tag
  `localhost/skybox/default:<version>` (currently
  `localhost/skybox/default:2.2.0`). It does **not** contain `skybox-mcp`.
- **User Containerfile image**: either registered in `config.json` `images`
  with absolute `containerfile` + `context`, or discovered at
  `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile` with the directory as
  context. Tagged `localhost/skybox/<name>:<version>`. Containerfiles do
  **not** need to copy `skybox-mcp` into their context. To reuse the agent base,
  declare its profile in the leading comment block and consume `SKYBOX_BASE`:

  ```dockerfile
  # skybox-base: arch-1
  ARG SKYBOX_BASE
  FROM ${SKYBOX_BASE}
  RUN pacman -S --noconfirm --needed rustup
  ```

  Skybox prepares the `arch-1` base image first and passes
  `--build-arg SKYBOX_BASE=localhost/skybox-base/arch-1:<version>`. A
  Containerfile without a `# skybox-base:` directive is built standalone with
  its own `FROM`, with no base preparation or injected build arg.
- **User prebuilt image**: its reference is used directly and is pulled with
  `podman pull` if absent locally. It does not need `skybox-mcp` baked in.
- **Runtime `skybox-mcp` shim**: every persistent session container and every
  one-off `skybox opencode` container gets a read-only single-file bind mount
  from the installed `$prefix/bin/skybox-mcp` to `/usr/local/bin/skybox-mcp`.
  The launcher validates that the host file is a regular executable and refuses
  before image preparation or state changes if it is missing, non-executable,
  or a symlink. The packaged binary is statically linked so it works across
  image libcs; no other host prefix path is mounted, and it is not a toolchain.
  A copy inside an image at that path would be shadowed by the mount.

Preparation is lazy on use. Every local Containerfile image (built-in, base
profile, and user-defined) invokes `podman build` on each launch rather than
skipping because its tag exists; Podman's layer cache reuses unchanged layers
and detects changed Containerfiles, build context files, and base image
contents. Local tags include the installed product version (2.2.0 in this
release), so a product upgrade also prepares fresh images. If a rebuilt image
has different content, an existing session container is recreated with the new
image while preserving session state. Prebuilt images are pulled only when
absent. In the default view, build/pull output is captured and each step prints
one concise `✔` line with its label, tag, and elapsed time (a live spinner on a
terminal; plain result lines otherwise), with the full captured Podman output
replayed before the error on failure. Pass `--verbose` (or set
`SKYBOX_VERBOSE=1`) to stream the full Podman output. A failure refuses the
session with a clear diagnostic **before** project or session state is created
or modified. Images must not bake in host credentials; the built-in images
contain none.

### Tooling rules

- **No host toolchain mounts.** Host `/usr` directories, cargo, node, mise,
  language tool directories, and host homes are not mounted. Each image is
  self-contained; register or discover a user image or Containerfile if you
  need another toolchain. The only host system-prefix mount is the validated
  single read-only `skybox-mcp` shim file described above.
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
socket for five fixed verbs:

```text
OpenCode in the session container (untrusted agent)
  └─ MCP tools: open_pr(repo, branch, base?, title, body)
                edit_pr(repo, number, title?, body?, base?)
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
        │ human-owned push/PR provenance and allow-pr grants
        ▼
     gh issue list/view/create (your gh login)
     gh pr view/edit (your gh login)
     git push → gh pr create (your SSH + gh login)
```

Two rules keep the boundary intact:

1. **The shim is untrusted transport.** It runs with the agent, contains no
   credential and no policy, and the agent can replace or bypass it. All
   authority and validation live in the host bridge.
2. **The bridge is not a `gh`/`git` passthrough.** It exposes five fixed verbs,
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
   checked out only in a worktree is fine) and differ from the default branch;
   the default is read from the recorded remote with `git ls-remote --symref`,
   not the export's agent-writable `origin/HEAD`. A **new** branch must start
   with one of `feat/`, `fix/`, `docs/`, `chore/`, `refactor/`, `test/`,
   `perf/`, `build/`, `ci/`, or `style/`. The prefix rule does not apply to the
   head of a granted PR: you already chose that name;
5. pushes a new branch, **fast-forwards a branch the bridge itself pushed**, or
   **fast-forwards the head of a granted PR**. For a bridge-owned branch it
   records the pushed commit under `$XDG_STATE_HOME/skybox/{push,pr}`; a later
   call may push only while the remote still points at that commit. A granted
   PR is gated by the grant instead, so revoking the grant stops future pushes.
   Every push is non-forced, so it can append but never rewrite history; a
   branch whose remote head moved elsewhere is refused without pushing;
6. accepts an optional `base`, the branch the PR targets. It must be a valid
   branch name, differ from `branch`, and already exist on the recorded remote
   (probed with `git ls-remote --heads`, never pushed). Without `base`, a
   granted PR's base is authoritative; otherwise the target is the default
   branch. Any existing remote branch is allowed as a base (no prefix rule):
   this is how an agent opens a **stacked** PR against a parent `feat/` branch;
7. verifies `gh` is authenticated for `github.com` before pushing, pushes with
   argv only — no shell, no force, hooks disabled, no submodule recursion,
   `GIT_TERMINAL_PROMPT=0` — then runs `gh pr create --head <branch> --base
   <base>` with bounded title/body, and returns the PR URL. If an open PR
   already exists for the same head and base, it returns that URL instead of
   creating a duplicate.

`edit_pr` changes metadata only — `title`, `body`, and/or `base` — and only for
a PR the bridge opened, or one you explicitly granted with `skybox allow-pr`:

- At least one of `title`, `body`, `base` is required; `title` is one non-blank
  line, `body` is bounded Markdown sent on stdin, and `base` must be a valid
  branch on the recorded remote that differs from the PR's head.
- The bridge refuses a PR it did not open and you did not grant, a closed or
  merged PR, a fork/cross-repository PR, and one whose recorded head changed,
  without editing anything. It never changes commits itself.
- It returns `{"number": N, "url": "https://github.com/…/pull/N"}`.

`skybox allow-pr <number> [project]` records an explicit grant for one PR in
the repository recorded for that session; `--list` and `--remove` manage the
grants. A grant is durable and repository-scoped; it permits `edit_pr` metadata
and **non-forced fast-forward pushes** to that PR's head branch, skips the agent
prefix rule for that head, and is re-checked on every push. A granted branch is
deliberately not recorded as bridge-owned, so revoking the grant removes push
authority. If the provenance state directory is unavailable, `open_pr` still
creates a new branch but refuses to update an existing one, and `edit_pr` is
disabled.

Provenance starts with this version. A branch the bridge pushed before the
record existed is not adopted automatically: grant its PR to update it, or push
a new branch.

The issue verbs use the recorded remote and `gh` (they do not push or run git
writes):

- `list_issues` runs `gh issue list --repo owner/repo --state open|closed|all
  --limit N` and returns `{"issues": [...]}` with number, title, state, url,
  author, labels and createdAt. `state` defaults to `open`; `limit` is 1–100
  and defaults to 30.
- `get_issue` runs `gh issue view <number> --repo owner/repo --json
  number,title,state,url,author,body,labels,createdAt,updatedAt,comments` and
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
list when no descriptor is present (for example in a standalone `skybox opencode`
container). A malformed descriptor is reported as a resource error.

### Enable it

The bridge is opt-in per session: run `skybox --bridge` instead of plain
`skybox`. The launcher starts one bridge per session on the session's host
socket and reuses a healthy one; the bridge runs detached (`setsid --fork`, cwd
`/`, logging to host-only `bridge.log`) and persists until `skybox unmount` or
`skybox session delete` stops it (or the record/socket is removed). Only the
session's runtime directory containing `bridge.sock` (and any staged `vm/`
snapshot) is mounted into the container, read-only at `/run/skybox`; the
bridge's record, `origins/`, `audit.log`, `bridge.log`, and `bridge.pid` stay in
`$XDG_STATE_HOME` and are never mounted.

Capabilities need `gh` authenticated as **you** for `github.com` and an SSH
`origin` remote:

```nu
gh auth login
git remote -v
```

The bridge runs `git` and `gh` on the host with your SSH configuration and
`ssh-agent`; it never mounts or forwards keys into the container. If the host
agent does not have the key, load it on the host (for example with `ssh-add`).
A failed SSH authentication reports the underlying diagnostic (for example
`Permission denied (publickey)`) and a host-side `ssh-add` hint; fix the host
key or agent and retry.

The default shared `opencode.json` already registers the `skybox` MCP server
using `/usr/local/bin/skybox-mcp`; edit that file on the host to change MCP
registration (the shared config directory is read-only in containers). Add
`"codemode": false` to the entry in the shared `opencode.json` on the host if
you want direct tool names instead of Code Mode. If
the agent's OpenCode policy is deny-by-default, allow `skybox_*` (for example
`skybox_open_pr`, `skybox_edit_pr`, `skybox_list_issues`,
`skybox_get_issue`, `skybox_create_issue`). That policy is a guardrail; it is
not the boundary,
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
- **Socket-only bridge exposure.** The runtime dir must be a real directory
  owned by you with no group/other permissions; the socket is `bridge.sock`,
  mode `0600`; the bridge refuses a symlinked socket/state dir and validates
  paths with `O_NOFOLLOW`. Bridge secrets stay in host-only state; the same
  runtime directory may contain only the session's explicit staged `vm/` SSH
  snapshot (`0600`/`0700`) when VMs are used.
- **Same-uid limitation.** Under `--userns=keep-id`, the in-container process
  has your host uid, so `SO_PEERCRED` reports your uid and **cannot**
  distinguish the sandboxed agent from your own host processes. The bridge does
  not use a distinct-uid peer check; it still validates the fixed verbs, the
  recorded export allowlist, and the recorded remote on every call, and only the
  intended session's socket is exposed. Option C (`--uidmap` + `:idmap`) is
  deferred; reopen it if a distinct-uid boundary is needed.
- **Provenance and grants are human-owned state.** The bridge records the
  commits it pushed and the PRs it opened under `$XDG_STATE_HOME/skybox`
  (`~/.local/state/skybox`; `0700` directories, `0600` files); `skybox allow-pr`
  writes the same `allow/` tree. The agent cannot read or write it because it
  is never mounted, and it survives `skybox session delete`. A grant is for one
  repository and PR (`owner/repo#N`), not another repository's PR with the same
  number. If the provenance state directory is unavailable, `open_pr` still
  creates branches but refuses to update an existing one, and `edit_pr` is
  disabled.
- **Branch content is not scoped.** The bridge controls the branch name, not the
  commits. Branch protection, required reviews, CI, and secret scoping on the
  remote remain your controls. A pushed branch can trigger CI; on a repository
  that exposes secrets to same-repo `pull_request` runs, that is a path the
  bridge does not fix.
- **The bridge runs with your authority.** A bug in its argument handling is a
  host-side escalation; keep it small, argv-only, shell-free, and limited to the
  five fixed verbs.
- **Optional supervisor hook.** When run manually, `skybox-bridge --socket
  <dir>/bridge.sock --state-dir <dir> [--provenance-dir <dir>]
  [--parent-pid <pid>]` accepts a parent PID to exit when that process exits;
  the launcher passes `--state-dir` and `--provenance-dir` and starts it without
  `--parent-pid`, so the session-scoped bridge persists until `skybox unmount`
  or `skybox session delete`.

---

## Security model and limitations

- **Boundary:** rootless Podman namespaces + explicit bind mounts + the
  human-owned capability bridge. It is not systemd/OS-user hardening (D1 is
  superseded), and the container is not a hypervisor boundary.
- **Containment:** the container sees only the canonical project, the session
  data directory (path-identical mounts), the shared read-only config directory
  (including global `AGENTS.md`), the writable shared auth file, and the
  read-only runtime directory containing the bridge socket plus any explicit
  per-session staged disposable-VM SSH snapshot. It does not see your host home, host SSH keys, host credentials, or
  host toolchains; the only guest key material visible is that run's disposable
  per-session copy under `/run/skybox/vm`. It runs as non-root uid/gid 1000 mapped to
  you, with all Linux capabilities dropped, `no-new-privileges`, a bounded PID
  limit, and a private tmpfs `/tmp`; container root maps to a subordinate uid,
  not host root. The only published network port is the managed server's
  loopback-only `127.0.0.1:<host-port>` mapped to container port 4096.
- **Host TUI is a thin client:** the host `opencode` TUI runs as your host user
  and connects to the session server over loopback with the generated password;
  agent tool calls, file edits, MCP calls, and credentials stay inside the
  container. It is not itself a sandbox for host-side OpenCode plugins; keep
  your host OpenCode config trusted and use the shared container config for
  sandboxed agent behavior.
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
- **Egress is open.** The container has normal network access for OpenCode model
  calls and image builds; there is no egress filtering. A prompt-injected agent
  can send anything it can read (including project/session contents and provider
  credentials in the shared auth file) to any reachable destination. Use
  per-session/provider scoping if that matters.
- **The shared agent layer is host-owned: config is read-only, auth is
  writable.** Shared `config/opencode/` (including global `AGENTS.md`, MCP
  registration, and agent/command/skill definitions) is mounted read-only in
  containers and edited on the host, so a session cannot silently rewrite
  instructions, shared definitions, or config for future projects. Provider
  auth stays writable so `skybox opencode auth login` persists across sessions.
  This layer lives under your XDG data directory and is never mounted or read
  as host OpenCode config, so it is not a host execution path; only the
  in-container server uses it. Do not put host credentials in it.
- **No host tooling mounts / no runtime system installs.** Toolchains come from
  images; the non-root capability-dropped container cannot install system
  packages at runtime. User-local installs live in session `home/` and persist,
  but are not shared across sessions. Host `opencode` is invoked directly only
  as the TUI client, never mounted or run inside the container; the
  in-container server has its own OpenCode from the selected image.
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
manually. Install/upgrade and `pacman -R` print the legacy migration/cleanup
instructions only while `/var/lib/opencode-agent` exists; once you remove the
directory, later package operations stay silent about legacy data. `pacman -R`
never deletes the legacy directory.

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
VM data `/var/lib/opencode-vm` and the skybox XDG VM trees
(`$XDG_STATE_HOME/skybox/vm` and `$XDG_DATA_HOME/skybox/vm`) are kept on
package removal as before.

---

## Remove

```nu
sudo pacman -R opencode-skybox
```

Removal deletes the installed binaries and image definitions and runs the
install hook cleanup; it does not delete legacy `/var/lib/opencode-agent` data
and prints its manual cleanup command only if that directory still exists.
Rootless session containers are managed by you, not a system service, and are
not removed by `pacman -R`. Stop and clean them first if desired:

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
logs) and the skybox XDG VM trees — `$XDG_STATE_HOME/skybox/vm` (per-run
original keys, registry, lock, last-id) and `$XDG_DATA_HOME/skybox/vm/ssh`
(copied keys, `known_hosts`, status, generated config). Run
`skybox vm down --all` before removing the package, then clean up deliberately:

```nu
skybox vm down --all
sudo rm -rf /var/lib/opencode-vm
let data_home = (if "XDG_DATA_HOME" in $env { $env.XDG_DATA_HOME } else { $env.HOME + "/.local/share" })
let state_home = (if "XDG_STATE_HOME" in $env { $env.XDG_STATE_HOME } else { $env.HOME + "/.local/state" })
rm -rf $"($state_home)/skybox/vm" $"($data_home)/skybox/vm"
```

Legacy VM data from older layouts is not migrated or deleted automatically:
`$XDG_STATE_HOME/opencode-vm` (default `~/.local/state/opencode-vm`) and
`~/.ssh/opencode-vm`. Managed `opencode-vm` blocks that earlier versions wrote
to a host `~/.ssh/config` are not modified or stripped; remove them manually if
desired, and remove the legacy directories when you no longer need them:

```nu
let state_home = (if "XDG_STATE_HOME" in $env { $env.XDG_STATE_HOME } else { $env.HOME + "/.local/state" })
rm -rf $"($state_home)/opencode-vm" $"($env.HOME)/.ssh/opencode-vm"
```

---

## Releasing

The product version is `[workspace.package].version` in the root `Cargo.toml`;
`packaging/PKGBUILD` derives `pkgver` from it and keeps only the Arch-specific
`pkgrel` (D17). PRs do not change the version: write conventional commit
subjects and the next SemVer version is derived from commits since the last
`vX.Y.Z` tag. After changes land on `main`, cut the release locally:

```nu
mise run release
git push --follow-tags
```

`mise run release` runs `cog bump --auto --annotated 'Release v{{ version }}'` with
cocogitto configured by `cog.toml`. It updates `[workspace.package].version` in
`Cargo.toml`, refreshes `Cargo.lock`, commits the bump, and creates the annotated
`vX.Y.Z` tag (so `git push --follow-tags` pushes it). A breaking commit (`fix!:`,
`feat!:`, or a `BREAKING CHANGE:` footer) bumps the major version; a `feat:`
bumps minor; a `fix:` bumps patch. The first run needs a baseline tag for the
version already shipped: with 2.2.0 in `Cargo.toml`, create
`git tag -a v2.2.0 7aa75f3 -m "Release v2.2.0"` once before bumping.

Release tags are annotated but **not signed**: unfortunately cocogitto 7.0.0
creates tags via libgit2 and has no tag-signing support, so signed release tags
are not available in this local flow (signing would need a manual re-tag step
before pushing).

Packaging is separate and manual: `cog bump` does not touch `packaging/PKGBUILD`.
Reset `pkgrel` to 1 for a new product version and refresh `sha256sums` by hand.
A packaging-only change bumps `pkgrel` (`./scripts/packaging` can bump `pkgrel`
and run `updpkgsums`); `source=()` names the canonical
`images/default/Containerfile` and
`Containerfile.base-arch-1::images/bases/arch-1/Containerfile`, and because
makepkg resolves local sources by basename in the packaging directory, the
tracked `packaging/Containerfile` and `packaging/Containerfile.base-arch-1`
symlinks point at them.

Built-in, base-profile, and user Containerfile image tags include the installed
version (`localhost/skybox/<name>:2.2.0` and
`localhost/skybox-base/arch-1:2.2.0` in this release), so a product bump
naturally prepares a fresh image on next use. The separate `vm/` crate keeps its
own tool version; it is not the product version. The version rules live in
`AGENTS.md` ("Versioning & releases"); why the version lives in Cargo.toml is
D4/D17 in `openspec/changes/archive/0000-baseline/decisions.md`.

---

## Verification

### Fresh-box acceptance checks

Build and install on a fresh Arch box, then check the package and rootless
preflight:

```nu
sudo pacman -U ./opencode-skybox-2.2.0-1-x86_64.pkg.tar.zst
skybox --version
sudo pacman -Ql opencode-skybox | rg 'skybox|images/(default|bases)'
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

The mounts should show `$prefix/bin/skybox-mcp` (default
`/usr/bin/skybox-mcp`) at `/usr/local/bin/skybox-mcp` read-only and no host
`/usr` directory or toolchain mounts; `file $prefix/bin/skybox-mcp` should
report a statically linked executable.

Check session paths, shared layer, and bridge exposure:

```nu
skybox list
ls $"($env.HOME)/.local/share/skybox/agent/config/opencode"
ls $"($env.HOME)/.local/state/skybox/sessions"
podman exec skybox-my-app-0123456789ab ls -l /run/skybox
```

For a bridged session, run `skybox --bridge`, verify the host-only
`origins/<name>`, `record.json`, `audit.log`, and `bridge.log` exist under
`$XDG_STATE_HOME/skybox/sessions/<session-id>/`, that `bridge.sock` (plus any
per-session staged `vm/` snapshot after `skybox vm up`) appears under
`/run/skybox` inside the container, and that `skybox unmount` or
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
developer/test override (default `$prefix/bin/skybox-mcp`, or
`/usr/bin/skybox-mcp` for the default prefix). The default test fixture creates
it in the fake `bin/` directory alongside `podman` and `skybox-bridge`; it is
not user configuration.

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
`$prefix/bin/skybox-vm` (default `/usr/bin/skybox-vm`), a separate Cargo binary
the package installs on x86_64, independent of session containers. By default
`skybox vm up` collapses its stages into four human phases (`prepare`, `boot`,
`ssh`, `access`) with a live spinner and one single-line `✔`/`✖` result per
phase; `skybox vm down` uses the same presentation (`prepare`, `stop`, `access`,
`cleanup`). `--verbose` (or `-v`) shows every `[n/N] name` stage with timing and
detailed output. A failure names the exact failing stage in the concise red
error line and shows captured detail; SSH probe stderr is suppressed while
waiting and only the last lines are printed if boot times out, and cloud-init
completion/failure is reported clearly. The end-of-run summary lists the run,
domain, alias, ssh command, latest alias, rsync copy line, and stop/list
commands. `NO_COLOR`, `TERM=dumb`, or non-terminal output disable color and
spinner animation and use plain single-line results. During the interactive
`sudo` password prompt the live spinner is cleared and paused, then resumed
afterward, so the prompt and input remain visible. Each `up` creates a per-run ed25519
key, bakes the public half into a cloud-init seed, and defines a libvirt domain
(`qemu:///system`, KVM, 4G, ssh forwarded to the first free loopback port from
4097) booting a pinned Debian 13 cloud image. QEMU runs as libvirt's own
`libvirt-qemu` account, so there is no extra user to create and no `kvm` group
change. It then keeps host-only state under `$XDG_STATE_HOME/skybox/vm`,
copies the per-run key and `known_hosts` to `$XDG_DATA_HOME/skybox/vm/ssh`, and
renders `Host vm-<id>` plus `Host vm` blocks with absolute paths into both a
host-facing `config` (opt-in `ssh -F` convenience) and a container-facing
`container/config` whose paths are `/run/skybox/vm/<id>/...`. The host
`~/.ssh/config` is untouched. The session launcher copies the container-facing
view into `<session-runtime-dir>/vm` (mounted read-only at `/run/skybox`) and
puts `Include /run/skybox/vm/config` in the session home's `.ssh/config`;
`skybox vm up`/`down` refresh existing session snapshots. Session containers
use rootless pasta `-T` to map only the configured VM SSH port range
(`VM_SSH_PORT`..`VM_SSH_PORT_MAX`, default `4097..4197`) to host loopback, so
the guest port remains bound to host `127.0.0.1` and is not exposed to the LAN
or unrelated networks. From inside the session container the agent can run
`ssh vm-<id>` or `ssh vm`, copy work in with
`rsync -az -e ssh ./ vm-<id>:/srv/ws/` (when rsync is installed in the image),
and test there. `skybox vm down <id>` powers that guest off, undefines the
domain, and removes its run dir, per-run key/config entries, and staged
snapshot entries; `skybox vm down --all` stops every guest it can find. With
exactly one run, plain `skybox vm down` still works. `VM_STATE` overrides the
state directory; `VM_AGENT_USER`/`VM_AGENT_HOME` are retired.

This does not change the skybox boundary: each guest has no host filesystem, no
host credentials, and its own per-run key that dies with it. It is a test box,
not a network jail — guest egress is open for `apt`/Docker. Inside a session
container the sandbox has no `/dev/kvm` and no host sudo, so `skybox vm up`/`down`
are human steps on the host. Canonical VM SSH material stays under
`$XDG_DATA_HOME/skybox/vm/ssh` (never under `skybox/agent/` or
`skybox/sessions/`), and only the explicit per-session staged copy is visible
read-only inside that session's `/run/skybox/vm`. Legacy VM state and keys from
older layouts are left in place for manual cleanup (see [Remove](#remove)).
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
| `openspec/changes/image-discovery-base-profiles/` | conventional image discovery and base-profile extension design, delta specs, and verification tasks |
| `openspec/changes/pr-update-grants/` | PR update provenance/grants, `edit_pr`, and `skybox allow-pr` design and delta specs |
| `openspec/changes/archive/0000-baseline/` | historical `Dn` decision records, architecture map, and security assessment |
| `AGENTS.md` | conventions and invariants for anyone (or anything) changing this repo |

`Dn` citations in this manual refer to the historical decision records in
`openspec/changes/archive/0000-baseline/decisions.md`; new design decisions and
rejected alternatives are recorded in each change's `design.md`. D1 (OS-user +
idmapped mount boundary), D3/D5/D13 (coding root and target naming), and parts of
D6/D12/D16/D19/D20/D23 are superseded or narrowed by the containerized change;
D2 (no W^X denial), D8/D11/D15/D18 (VMs), D14 (egress crate split), D17 (version
source), and D21/D22 (fixed verbs and PR base behavior) still stand.
