# opencode-skybox

Run OpenCode as a dedicated OS user (`opencode-agent`) behind a systemd
service, and hand it **only the project you choose**, on demand, from any
shell.

`skybox` exports the current directory into the agent's private tree as a
**kernel idmapped bind mount**: your files appear owned by the agent *inside
the mount* (so the agent can edit them), while files the agent creates are
stored as **you** on disk. The agent never receives your account or any of
your other permissions.

---

## Why this exists

Running a coding agent as your own account is risky. An agent reads files, runs
shell commands, and writes files; if it runs as **you**, it can read your SSH
keys, your browser profile, your other projects — everything you can. OpenCode's
permission rules are a *guardrail*, not a boundary: `shell` commands run with
the full authority of the host user, and a confused or malicious agent can
bypass pattern-matched rules.

The robust fix is a **separate OS user**: what you export is what the agent has,
enforced by the kernel. But a separate user cannot edit your files, and files it
creates belong to it. `skybox` bridges exactly that gap — for one directory at a
time, and nothing more.

---

## How the export works

In a project directory:

```sh
skybox
```

`skybox --version` prints the installed product version; `skybox --help` lists
the client's own flags.

That command (after one `sudo` prompt) runs the equivalent of:

```sh
mount -o bind,nosuid,nodev,X-mount.idmap=u:<you>:<agent-uid>:1 g:<you>:<agent-gid>:1 \
      "$PWD" /var/lib/opencode-agent/coding/<basename>
```

The idmap is the whole trick. `mount(8)` defines it as:

> the **inner** ID is the starting ID **as stored in the filesystem**, and the
> **outer** ID is the starting ID **as it appears in the new mount**.

So with you at `1000:1000`, the agent's uid `1001`, and the service's effective
group (`Group=agent-workspace`) `1002`:

| | On disk (as you) | Inside the mount (as the agent) |
|---|---|---|
| Your existing files | `1000:1000` | appear `1001:1002` → agent can edit |
| Files the agent creates | stored `1000:1000` | created as `1001:1002` → still yours |

The **gid side must map the group the server process actually runs as** — the
unit's `Group=agent-workspace`, which exists only so the sidecar is readable by
you — not `opencode-agent`'s passwd primary group. Cover the wrong gid and the
caller's `fsgid` is unmapped, so the kernel's `fsuidgid_has_mapping()` rejects
every creation (`O_CREAT`/`mkdir`/`O_TMPFILE`) with `EOVERFLOW`, while writes to
existing files keep working. `skybox` therefore takes the gid from the sidecar,
which `write-sidecar` creates as that same runtime identity.

A single `b:<you>:<agent>:1` entry is used when the uid and gid pairs happen to
match; otherwise separate `u:`/`g:` entries (multiple mappings in one
`X-mount.idmap` are **space**-separated). This reproduces the one bindfs feature
the old design used (`--map=$USER/opencode-agent`) in the kernel.

### Why an idmapped mount, not bindfs

An earlier design used a root-run `bindfs` FUSE mount; the current one uses
`X-mount.idmap`:

- **No FUSE daemon** — no `/etc/fuse.conf`, no `allow_other`, no bindfs process,
  and no FUSE round-trips on the agent's read/write/git traffic.
- **No AUR dependency** — `bindfs` is not in the official repos; `mount` is
  already present on every Arch system (util-linux ≥ 2.39 for `X-mount.idmap`).
- **Kernel-accurate semantics** — file creation is reverse-mapped by the VFS, so
  there is no daemon to keep in sync.
- **`nosuid,nodev` restore what FUSE gave us for free** — bindfs silently ignores
  setuid/setgid bits and denies device nodes; a native bind mount does not, so we
  ask for it explicitly.

---

## Components

| Piece | Where | What it does |
|---|---|---|
| Service | `opencode-agent.service` | Runs `opencode serve` on `127.0.0.1:4096` as `User=opencode-agent`, hardened (`ProtectSystem=strict`, `NoNewPrivileges`, empty `CapabilityBoundingSet`, `SystemCallFilter`, …). W^X (`MemoryDenyWriteExecute`) is intentionally **off** — see D2. |
| Sidecar | `/run/opencode-agent/server.json` | `{"url","password","projects_root"}`, rewritten by `write-sidecar` on every start (tmpfs runtime state). Owner `opencode-agent:agent-workspace`, mode `0640`. |
| Password | `/etc/opencode-agent/password` | `OPENCODE_SERVER_PASSWORD=…` read by systemd as root (`root:root 0600`); the agent never needs to read it. |
| Client | `/usr/bin/skybox` | Reads the sidecar, exports the cwd with an idmapped mount, lists and unmounts exports, health-checks the server, optionally starts the capability bridge (`--bridge`), and runs `opencode --server … <agent-side-path>` as a child. It forwards no OpenCode flags; `skybox opencode …` is the explicit agent-side CLI. |
| VM driver | `/usr/bin/skybox-vm` | x86_64 only. Human-run libvirt lifecycle for one or more disposable test guests; `skybox vm up`/`down`/`list` dispatches to it before the sidecar is read. The agent cannot boot it (no `/dev/kvm`, no sudo). |
| Capability bridge | `/usr/bin/skybox-bridge` | Runs as **you**; one per `skybox --bridge` session, listening on `coding/.bridges/<uid>/bridge-<pid>.sock`, and executes the narrow `open_pr`, `edit_pr`, `list_issues`, `get_issue` and `create_issue` verbs after checking a live export and the remote recorded at export time. |
| MCP shim | `/usr/bin/skybox-mcp` | Runs as `opencode-agent` inside the server's sandbox; advertises the capability manifest and forwards calls to the bridge, and serves the read-only `skybox://exports` resource from the mount table. Contains no credential and no policy. |
| Coding root | `/var/lib/opencode-agent/coding` | Mount targets live here. Disk-backed (a package directory under `/var/lib`, not tmpfs), `root:agent-workspace 0750`, flushed at every boot by a `tmpfiles.d` `D` entry — so it has the same reboot lifetime the tmpfs `RuntimeDirectory` had. `coding/worktrees/` is the agent-owned scratch space. |

The shared group `agent-workspace` has three jobs: letting **you** read the
sidecar's password, traverse the (0750) package directory to reach the coding
root, and reach the per-user capability socket (owned by you, group
`agent-workspace`). There is no shared *home* directory, no setgid, no default
ACLs, and no `/srv`.

The coding root deliberately does **not** live under the agent's `0700` home:
the human client's `opencode` process must `chdir()` into the mount, and the
package dir is the only shared surface. Earlier it was the service's tmpfs
`RuntimeDirectory` (`/run/opencode-agent/coding`); that spent RAM/swap on
worktree checkouts and build dirs and was capped by systemd's compiled-in `/run`
size (`size=20%`), so it moved to disk. The private home stays `0700` and the
boot flush is preserved via `D` (the sidecar stays in the tmpfs runtime dir: it
is regenerated on every start).

The coding root itself is **root-owned**; `skybox` creates mount targets there.
The agent can traverse it and works inside a mounted target, but cannot replace
a target with a symlink before your `sudo mount` — the mount table is a
trustworthy record of what you exported (D13). Its writable scratch space is
`coding/worktrees/`, owned by the agent.

The agent-side path is what `skybox` passes to `opencode` — the server resolves
files relative to that path, so your own `~` path is never handed to the agent.

`skybox` does not `exec` the chat client. It stays alive as the terminal's
foreground process-group leader, with its own cwd left at your directory, while
`opencode` (a child) `chdir()`s into the export. Terminal clients that open a
new window in the foreground process's cwd — Alacritty's `SpawnNewInstance`
(`Ctrl+Shift+N`) reads `/proc/<pgid>/cwd` — therefore open at your original
workdir instead of the read-only agent-side path (D23).

`skybox`, `skybox-mcp` and `skybox-bridge` are Rust binaries from one workspace.
`skybox-vm` is a separate Cargo project that the package installs on x86_64:
`skybox vm …` execs it, so the agent-side lock does not gain the VM's
dependencies. The runtime split is the security boundary; the Cargo dependency
graph is the audit trail. `skybox-egress` is the only crate that names a remote
destination or builds a `git push`/`gh` command line, and only `skybox-bridge`
may link it. The full component map, egress table and enforcement checks are in
[`docs/architecture.md`](docs/architecture.md).

---

## How `skybox` decides where to mount

For `src = realpath($PWD)` and `target = $projects_root/$(basename $src)`:

1. **Already mounted from this source?** Reuse it. Detection is `mountpoint -q`
   plus a device:inode comparison (`stat -c '%d:%i'`): a bind mount presents the
   source inode unchanged, which identifies the source without a `--fsname`
   equivalent (bind mounts have none).
2. **Target taken by a *different* source** (basename collision), or the
   basename is reserved (`worktrees`, `.bridges`)? Fall back to a deterministic
   `$projects_root/<basename>-<sha256[:8]>` of the realpath.
3. Otherwise mount at the clean `<basename>` (a leftover empty mountpoint from a
   previous unmount is reused, not treated as a collision).

`skybox unmount` reverses this for the current directory — including the
hashed target on a collision — and `skybox unmount <project>` closes a named
export. `skybox list` shows the open ones: the project name (the coding-root
entry the agent sees) and the host directory it came from, when the mount table
still lets us reconstruct it. `<project>` can be a name from `skybox list`, an
agent-side path under the coding root, or the host path of the exported
project. `skybox --bridge` also starts the capability bridge for this session;
without it, no bridge process runs.

Mounts live until **reboot or `skybox unmount`**, not until the client exits:
other terminals share the same server and may still be using the mount.

A bind mount is pinned by any process with a cwd, root, or open file *inside* it
— usually the `opencode` client, which `chdir()`s into the agent-side path.
`skybox unmount` names those processes (matching resolved
`/proc/<pid>/{cwd,root,fd}` paths — **`fuser -m` cannot**, because a bind mount
shares its source's `st_dev`, so `fuser` matches by device and lists the whole
filesystem), then falls back to a lazy `umount -l`. A lazy unmount only
*detaches* the mount: anything still holding it keeps the old, detached
instance — **including its idmap** — so quit or restart those processes before
re-running `skybox`, or the session keeps using the stale mount (an old idmap
keeps failing creation with `EOVERFLOW`).

---

## Agent-side OpenCode commands

`skybox` opens the chat; it does not forward flags to OpenCode. Commands that
must run as `opencode-agent` — provider login, MCP registration, model listing —
go through the explicit subcommand:

```sh
skybox opencode auth login
skybox opencode mcp add skybox --global -- /usr/bin/skybox-mcp
skybox opencode mcp list
```

It runs `sudo -u opencode-agent -H opencode …` in the agent's home, so it reads
and writes the **agent's** config and credentials, not yours. It does not mount
the cwd or need the server; use plain `skybox` for a project session. `mcp add`
writes the default Code Mode entry; set `"codemode": false` by hand if you want
the direct tool name (see "Capabilities").

---

## Capabilities: pull requests and issues

An exported repository is editable but has no authority to push or call GitHub.
`skybox` starts a **bridge** as you, in the same session, and the agent gets
five narrow verbs through it:

```text
opencode server (opencode-agent)
  └─ MCP tools: open_pr(repo, branch, title, body, base?)
                edit_pr(repo, number, title?, body?, base?)
                list_issues(repo, state, limit)
                get_issue(repo, number)
                create_issue(repo, title, body)
        │ stdio, JSON-RPC
        ▼
  skybox-mcp (opencode-agent; untrusted transport)
        │ Unix socket, SO_PEERCRED
        ▼
  skybox-bridge (you)
        │ live mount allowlist + recorded remote + human-owned state
        ▼
     gh issue list/view/create (your gh login)
     git push → gh pr create → gh pr edit (your SSH + gh login)
```

Two rules keep the boundary intact:

1. **The shim is untrusted transport.** It runs as the agent, contains no
   credential and no policy, and the agent can replace or bypass it. All
   authority and validation live in the bridge.
2. **The bridge is not a `gh` passthrough.** It exposes five fixed verbs, not
   `gh_api(args)` or `git(args)`. The agent already has arbitrary execution
   *inside* the sandbox; the bridge must not lend it arbitrary execution
   *outside* it.

### What they accept

`repo` is the **agent-side** path of a live export — the exported checkout, not
your host path and not the GitHub/Git remote. A subdirectory of the export is
accepted. A worktree under `coding/worktrees/` is not an export: if you
developed in one, pass the exported main checkout as `repo` and the worktree's
branch name as `branch`; the branch is visible through the shared git directory,
and it does not need to be checked out in the export.

For every verb the bridge:

1. resolves it to the source of a live, idmapped bind mount under `coding/`,
   and requires that source to be owned by you;
2. compares `remote.origin.url` with the value `skybox` recorded when you
   started the session, and refuses a remote that changed afterwards (review
   `git remote -v` before exporting a repository you do not fully trust: the
   snapshot trusts what is in your working tree at that moment);
3. accepts only GitHub **SSH** remotes (an alias such as `github:owner/repo`
   is fine; HTTPS is not, because a repository-controlled credential helper
   would be another way to execute code as you).

`open_pr` additionally:

4. requires `branch` to exist as a local ref in the exported checkout (a branch
   checked out only in a worktree is fine) and differ from the default branch;
   the default is read from the recorded remote, not the export's writable
   `origin/HEAD`. A **new** branch must start with one of `feat/`, `fix/`, `docs/`, `chore/`,
   `refactor/`, `test/`, `perf/`, `build/`, `ci/`, `style/`. The prefix rule
   does not apply to the head of a PR you granted: you already chose that name;

5. pushes a new branch, **fast-forwards a branch the bridge itself pushed**, or
   **fast-forwards the head of a granted PR**. For a bridge-owned branch it
   records the pushed commit under `$XDG_STATE_HOME/skybox`; a later call may
   push only while the remote still points at that commit. A granted PR is
   gated by the grant instead, so revoking the grant stops future pushes. Every
   push is non-forced, so it can append but never rewrite history;
6. accepts an optional `base`, the branch the PR targets. It must be a valid
   branch name, differ from `branch`, and already exist on the recorded remote
   — the bridge probes it with `git ls-remote --heads` and never pushes it.
   Without `base`, the target is the default branch. Any existing branch on
   the remote is allowed (no prefix rule): this is how an agent opens a
   **stacked** PR against a parent `feat/` branch;
7. pushes with argv only — no shell, no force, hooks disabled, no submodule
   recursion, `GIT_TERMINAL_PROMPT=0` — then runs `gh pr create --head
   <branch> --base <base>` with a bounded title/body. A second call for the
   same head and base returns the existing PR's URL.

`edit_pr` changes metadata only — `title`, `body`, and/or `base` — but only for
a PR the bridge opened, or one you explicitly granted with `skybox allow-pr`:

- The bridge refuses a PR it did not open and you did not grant, even though
  your `gh` login could edit it. Repository-wide `gh pr edit` authority is not
  handed to the agent.
- `base` must be a valid branch name, differ from the PR's head, and already
  exist on the recorded remote. It is never pushed.
- It refuses a closed/merged PR and a PR whose head is in a fork
  (`isCrossRepository`), and it never changes commits itself. The same grant
  also lets `open_pr` fast-forward that PR's head branch, non-forced.
- It returns `{"number": N, "url": "https://github.com/…/pull/N"}`.

`skybox allow-pr <number> [project]` records an explicit grant for one PR in the
repository recorded for that live export. `skybox allow-pr --list` shows the
grants and `skybox allow-pr --remove <number> [project]` revokes one. The grant
is durable and repository-scoped (`owner/repo#N`), stored in the human's state
directory; it is not tied to a session or a bridge process. It permits both
`edit_pr` metadata and **non-forced fast-forward pushes** to that PR's head
branch; it never permits a force-push or a push to the default branch, and
`project` defaults to the current directory. Run `skybox --bridge` in the
project first, because the command resolves the repository from the remote
snapshot the bridge trusts.

Provenance starts with this version. A branch the bridge pushed before the
record existed is not adopted automatically: grant its PR to update it, or push
a new branch. A granted PR is a grant for that PR's head branch; it does not
make the branch bridge-owned, so revoking the grant removes the push authority.

The issue verbs use the same recorded remote and never run `git`:

- `list_issues` runs `gh issue list --repo owner/repo --state open|closed|all
  --limit N` and returns `{"issues": [...]}` with number, title, state, url,
  author, labels and createdAt. `state` defaults to `open`; `limit` is 1–100
  and defaults to 30.
- `get_issue` runs `gh issue view <number> --repo owner/repo --comments` and
  returns `{"issue": {...}}`, including the body and comments.
- `create_issue` runs `gh issue create --repo owner/repo --title=… --body-file -`
  and returns `{"url": "https://github.com/…/issues/N"}`. The title is one
  non-blank line; the body is Markdown, bounded, and sent on stdin.

`open_pr` returns `{"url": "https://github.com/…/pull/N"}`. If an open PR
already exists for the same head and base, it returns that URL instead of
creating a duplicate.

For a stack, push the parent branch first, then call `open_pr` for the child
with `base` set to the parent. GitHub retargets the child onto the parent's base
when the parent branch is deleted after its PR merges; if the parent is
squashed, the child may still need a rebase before review.

The shim also serves one read-only MCP resource, `skybox://exports`. Its JSON
lists the same live exports as `skybox list`: project name, agent-side path, and
host source when the mount table lets us rebuild it. Worktrees under
`coding/worktrees/` are not listed. The resource reads the mount table directly,
asks no bridge, handles no credential, and adds no write verb (D20).

### Enable it

The bridge is opt-in: run `skybox --bridge` (instead of plain `skybox`) in the
session where you want capabilities. There is no service restart and nothing
left running afterwards — each bridge lives and dies with the client that
started it, so every session that wants capabilities passes the flag. It needs
`gh` authenticated as *you* for `github.com`, and an SSH remote for `origin`:

```sh
gh auth login
git remote -v
```

The agent's OpenCode config is manual, like the permissions policy. Add the
shim to `/var/lib/opencode-agent/home/.config/opencode/opencode.json`:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "skybox": {
        "type": "local",
        "command": ["/usr/bin/skybox-mcp"],
        "codemode": false
      }
    }
  }
}
```

The equivalent command is:

```sh
skybox opencode mcp add skybox --global -- /usr/bin/skybox-mcp
```

`mcp add` cannot set `codemode`; add `"codemode": false` to the generated entry
if you want the direct tool name instead of Code Mode.

If the agent's policy is deny-by-default, allow `skybox_*` (for example
`skybox_open_pr`, `skybox_edit_pr`, `skybox_list_issues`, `skybox_get_issue`,
`skybox_create_issue`). That rule is a guardrail, not the boundary: the agent
can reach the socket directly because it shares the agent uid. OpenCode watches
its config and reloads MCP servers, so a running server picks the entry up
without a restart.

### Lifecycle and limits

- The bridge is detached from the terminal (cwd `/`, so it does not pin the
  export) but watches the `skybox` client PID and exits when that client does.
  Each `skybox --bridge` session starts its own bridge, so a second terminal
  that also passes `--bridge` keeps its own capability. The bridge re-reads the
  mount table on every call, so `skybox unmount` removes the repository from the
  allowlist immediately. For a 24/7 headless setup, run `skybox-bridge` under
  `systemd --user` with `--parent-pid 0` (and arrange `SSH_AUTH_SOCK`).
- The socket lives at `coding/.bridges/<your-uid>/bridge-<pid>.sock`
  (`0660`, group `agent-workspace`); the per-user directory is yours (`0750`),
  and each `skybox --bridge` session starts its own bridge. `coding/.bridges/`
  itself is root-owned, so the agent cannot replace the state next to the
  sockets.
- **Every session shares the agent uid.** A bridge can tell that the caller is
  `opencode-agent` (`SO_PEERCRED`), but not which agent or session: the agent
  gets the union of every running bridge and the exports they own. Per-agent
  scoping needs a separate OS user/server, the direction in
  `docs/ideas/containers-vs-os-user.md`. `edit_pr`'s provenance and `allow-pr`
  grants are therefore **per repository and PR**, not per session: they narrow
  which PRs the agent may update, not which agent may update them.
- **Provenance and grants are human-owned state.** The bridge records the
  commits it pushed and the PRs it opened under `$XDG_STATE_HOME/skybox`
  (`~/.local/state/skybox`; `0700`, files `0600`). `skybox allow-pr` writes the
  same tree. The agent cannot read or write it; `coding/.bridges/` (which is
  cleared at boot) only holds the live sockets, origin snapshots and audit log.
  If the state directory is unavailable, `open_pr` still creates branches but
  refuses to update an existing one, and `edit_pr` is disabled.
- **Branch content is not scoped.** The bridge controls the branch name, not
  the commits: the agent controls those. Branch protection, required reviews,
  CI and secret scoping on the remote are the remaining controls. A pushed
  branch can also trigger CI; on a repository that exposes secrets to same-repo
  `pull_request` runs, that is an exfiltration path the bridge does not fix.
- **The bridge runs with your authority.** A bug in its argument handling is a
  real escalation across the boundary; keep the code small, argv-only, and free
  of shell interpolation. The fixed verbs are `open_pr`, `edit_pr`,
  `list_issues`, `get_issue` and `create_issue`.

---

## Requirements

- Linux with idmapped-mount support (kernel ≥ 5.12; btrfs ≥ 5.15, ext4/xfs/fat
  and others). The **source** filesystem must support it.
- util-linux ≥ 2.39 (`mount -o X-mount.idmap=…`, `setsid`), `coreutils`,
  `curl`, `git` — all in `base`/official repos.
- `sudo` for the one-time mount per project.
- Building the package needs `cargo` (`makedepends`); the installed binaries
  need no Python or Rust runtime.
- For capabilities (`open_pr`, `edit_pr`, `list_issues`, `get_issue`,
  `create_issue`):
  `gh` (github-cli) authenticated as you for `github.com`, and an SSH remote for
  `origin` (for example an alias from your `~/.ssh/config`). Both are optional
  if you do not use capabilities.
- For `skybox vm`: x86_64, `/dev/kvm`, and `libvirt`, `qemu-base`, `qemu-img`,
  `cloud-image-utils`, `passt` (optional dependencies of the package). The
  guest lifecycle is a human step; the agent connects over `ssh vm-<id>` (or
  `ssh vm` for the newest guest).

---

## Install

```sh
sudo pacman -U opencode-skybox-1.6.0-1-x86_64.pkg.tar.zst
sudo usermod -aG agent-workspace "$USER"   # then re-login (or: newgrp agent-workspace)
skybox                                     # from any project directory
```

The package creates the `agent-workspace` group and the `opencode-agent` system
account (a package owns its service account — cf. `postgres`, `mysql`), generates
`/etc/opencode-agent/password`, and enables/starts the service. The agent user
must be configured once with a deny-by-default `permissions` policy and provider
credentials (see `commitments.md`); `skybox opencode auth login` edits the agent's
own credentials. If you want the agent to open pull requests, also add the
`skybox` MCP entry from "Capabilities" and run `gh auth login` as yourself — both
are manual by design.

Everything in `packaging/` installs under `/usr`. The three workspace binaries
are built from the repository root, and on x86_64 the separate `vm/` crate is
built and installed as `/usr/bin/skybox-vm`. `prepare()` copies `Cargo.toml`,
`Cargo.lock`, `crates/` and the `vm/` sources into the build directory (makepkg
would flatten a local `source=()` tree), fetches the locked crates for both
projects, and the build runs with `--locked --offline`. The service, tmpfiles
and sidecar remain plain files next to the `PKGBUILD`. Maintenance scripts live
outside it, in `scripts/`, and are wired up as
[mise](https://mise.jdx.dev/) tasks (`mise tasks`).

---

## Releasing

The product version is `[workspace.package].version` in the root `Cargo.toml`;
`packaging/PKGBUILD` derives `pkgver` from it and keeps only the Arch-specific
`pkgrel` (D17). A **behavior change** bumps the Cargo version; a
**packaging-only** change bumps `pkgrel`. `mise run release` does the bump and
refreshes `sha256sums` in one step:

```sh
mise run release                   # refresh the sums, pkgrel + 1
mise run release --pkgver 1.6.0    # a real version change (resets pkgrel to 1)
```

Keeping the version in TOML also gives a future Nix flake a machine-readable
source (`builtins.fromTOML`) and lets `skybox --version` report
`CARGO_PKG_VERSION` directly. The separate `vm/` crate keeps its own tool
version; it is not the product version.

The rule lives in `AGENTS.md` ("Versioning & releases"); why the version moved
from the PKGBUILD to Cargo.toml, and how it relates to the retired `rev. N`
labels: D4 and D17.

The task body is `scripts/release`, a small bash script that leans on
`updpkgsums`: that regenerates the checksum block from the files in `source=()`
order, which is what makepkg itself expects (sums are matched to sources
**positionally**, so a hand-pasted block that is reordered or partly updated
verifies the wrong file against the wrong hash). It then bumps the version:
`pkgrel` goes up by one, and on `--pkgver` it rewrites the Cargo workspace
version and refreshes `Cargo.lock` (`cargo update --workspace`).
`updpkgsums` writes the `PKGBUILD` only after makepkg succeeds, so a failure
leaves it untouched. Inspect the result with
`git diff Cargo.toml Cargo.lock packaging/PKGBUILD`; committing and tagging
stay manual — the commit message is the release note.

After changing the tools, run `mise run test`, `cargo test --manifest-path
vm/Cargo.toml`, and `mise run check-egress`. The package build itself fetches
crates in `prepare()` and builds with `--locked --offline`; both `Cargo.lock`
files are committed.

---

## Verifying

```sh
systemctl status opencode-agent
ls -l /run/opencode-agent/server.json      # opencode-agent agent-workspace 0640
id -nG opencode-agent "$USER"              # both list agent-workspace
ls -ld /var/lib/opencode-agent          # 0750 root agent-workspace
ls -ld /var/lib/opencode-agent/home     # 0700 opencode-agent opencode-agent
ls -ld /var/lib/opencode-agent/coding   # 0750 root agent-workspace
ls -ld /var/lib/opencode-agent/coding/worktrees  # 0750 opencode-agent agent-workspace
# $HOME comes from the passwd entry:
tr '\0' '\n' < "/proc/$(pgrep -f 'opencode serve')/environ" | grep '^HOME='
#   -> HOME=/var/lib/opencode-agent/home
```

In a project, after `skybox`:

```sh
findmnt -T /var/lib/opencode-agent/coding/<basename> -o TARGET,SOURCE,FSTYPE,OPTIONS
mountpoint /var/lib/opencode-agent/coding/<basename>
find /var/lib/opencode-agent/coding/.bridges -maxdepth 2 -name 'bridge-*.sock' -ls

# idmap direction: agent-side file shows the agent's uid:gid …
stat -c '%u:%g %n' <your-project>/some-file \
                   /var/lib/opencode-agent/coding/<basename>/some-file
# … and a file created there is stored as YOU. Reproduce the *service*
# identity (Group=agent-workspace), not the passwd primary group —
# plain `sudo -u opencode-agent` uses the primary group and hides a broken
# gid mapping (creation would keep failing with EOVERFLOW for the service):
sudo -u opencode-agent -g agent-workspace touch /var/lib/opencode-agent/coding/<basename>/probe
stat -c '%u:%g %n' <your-project>/probe
```

After a reboot, `/var/lib/opencode-agent/coding` is empty again except for the
recreated `worktrees/` (the tmpfiles `D` entry) while `home/` is intact.

If the agent-side path does not appear in the server at all, that is a mount
*propagation* issue (the unit runs in its own mount namespace), not a mapping
issue — see limitations.

---

## Disposable test VMs

For work that wants a machine of its own — Docker/podman, system packages, an
opaque build script — the host can boot one or more disposable Debian guests:

```nu
sudo pacman -S --needed libvirt qemu-base qemu-img cloud-image-utils passt
skybox vm up
skybox vm up --id build2          # a second guest, on the next free port
skybox vm list
```

`skybox vm up`, `down` and `list` dispatch to `/usr/bin/skybox-vm`, a separate
Cargo binary the package installs on x86_64. The lifecycle commands print
`[n/N]` stage headers, so a slow or failed step is named. Each `up` creates a
per-run ed25519 key, bakes the public half into a cloud-init seed, and defines a
libvirt domain (`qemu:///system`, KVM, 4G, ssh forwarded to the first free
loopback port from 4097) booting a pinned Debian 13 cloud image. QEMU runs as
libvirt's own `libvirt-qemu` account, so there is no extra user to create and no
`kvm` group change. It then installs that key plus a `Host vm-<id>` block into
the agent's `~/.ssh/config`; `Host vm` is a convenience alias for the newest
guest. The agent runs `ssh vm-<id>`, copies work in with
`rsync -az -e ssh ./ vm-<id>:/srv/ws/`, and tests there. `skybox vm down <id>`
powers that guest off, undefines the domain, and removes its run dir and key;
`skybox vm down --all` stops every guest it can find. With exactly one run, plain
`skybox vm down` still works.

This does not change the skybox boundary: each guest has no host filesystem, no
host credentials, and its own per-run key that dies with it. It is a test box,
not a network jail — guest egress is open for `apt`/Docker. The agent cannot boot
one itself (its sandbox has no `/dev/kvm` and no sudo), so `skybox vm up`/`down`
are human steps. The commands work even when the `opencode-agent` service is
stopped. Build layout and failure notes: `vm/README.md`.

For development, `mise run vm:build` builds `vm/target/release/vm` and
`mise run vm:up` runs that binary directly. Point the dispatcher at a dev build
with `with-env { SKYBOX_VM: './vm/target/release/vm' } { skybox vm up }`.

---

## Rotating the password

The password is generated once by the `.install` hook, lives in
`/etc/opencode-agent/password` (root:root `0600`, read by systemd as root), and
is never read by the agent. Rotation is manual:

```sh
sudo systemctl stop opencode-agent
sudo sh -c 'umask 077; printf "OPENCODE_SERVER_PASSWORD=%s\n" "$(head -c 32 /dev/urandom | base64)" > /etc/opencode-agent/password'
sudo systemctl start opencode-agent
```

`write-sidecar` rewrites `/run/opencode-agent/server.json` on every start, so a
new `skybox` picks the password up immediately. Already-running clients keep the
old one in their environment and fail to authenticate until restarted; web
sessions are signed out.

---

## Security model

- **Containment:** the agent runs as `opencode-agent`; it gets none of your
  identity, groups, or capabilities, and cannot read anything you did not
  export. The idmap only relabels IDs on that one mount; it does not put the
  agent into your account.
- **Within the exported subtree** the agent is the *apparent owner*, so it can
  read, write, `chmod`, and delete there — including touching the real files
  through the mount. That is the same power bindfs `--map` gave it, and it is the
  point: "do changes as the user, for this worktree."
- **`nosuid,nodev`** keep setuid/setgid and device nodes inert on the mount; the
  service additionally sets `RestrictSUIDSGID=true`.
- **W^X is intentionally off** (`MemoryDenyWriteExecute=false`). It is not the
  boundary (the OS user + mount is), the agent already runs code from the
  export, and it hard-breaks Node/WASM (V8 aborts; `--jitless` removes
  WebAssembly), `hk`, and `gdb`. Rationale and evidence: D2 in
  `docs/decisions.md`.
- **Non-recursive bind:** nested mounts under the exported directory are not
  exposed (same as bindfs), which is good for containment.
- **Capabilities cross the boundary only through the bridge.** The agent never
  receives a GitHub credential. `open_pr`, `edit_pr` and the issue verbs are
  executed by a process you own, limited to live exports and the remote recorded
  when you ran `skybox`. `open_pr` only updates branches whose remote head is
  the commit the bridge itself pushed, or the head of a PR you granted with
  `skybox allow-pr`; `edit_pr` only touches PRs the bridge opened or you
  granted. That provenance lives in `$XDG_STATE_HOME/skybox`, which the agent
  cannot write. The bridge's authority is yours, so its argv handling is
  boundary code.
- **Guardrail on top:** the OS user is the boundary; a deny-by-default
  `permissions` policy in the agent user's OpenCode config is the guardrail.

---

## Known limitations

- **Root at mount time.** The mount is created with one `sudo` per project (as
  with bindfs).
- **Unmapped IDs collapse to `65534` (nobody/nogroup).** Anything in the worktree
  not owned by you (and your mapped gid) becomes overflow and is not writable.
  A git worktree is normally uniformly yours; verify if yours is not.
- **Source filesystem support required.** If a project lives on NFS or another
  filesystem without idmapped-mount support, the mount fails. Your `~` is
  btrfs, which supports it.
- **Mounted subtree is owner-power**, as described above — idmapped mounts do not
  give a *narrower* privilege than bindfs did.
- **The capability bridge trusts the remote at export time.** `.git/config` is
  writable by the agent, so `skybox` snapshots `remote.origin.url`; changing
  the remote after the export makes every capability refuse until you re-run
  `skybox`. HTTPS remotes are not supported.
- **Only an exported repository root can open a PR.** Export the repository
  (or worktree) root, not a subdirectory of a larger repository; the bridge
  refuses a git root outside the export.
- **The bridge is opt-in and session-bound.** Plain `skybox` starts no bridge;
  `skybox --bridge` starts one that watches the client and exits with it. A
  second terminal can start a fresh bridge by running `skybox --bridge`; for a
  24/7 headless setup, run it under `systemd --user` with `--parent-pid 0` and
  arrange `SSH_AUTH_SOCK` deliberately.
- **Coding root consumes disk.** Worktrees and build artifacts under
  `/var/lib/opencode-agent/coding` live on disk (the root subvolume) instead of
  RAM/swap, but they are not quota-limited and are only cleared at reboot.
- **Mount namespaces.** The service runs under systemd hardening
  (`ProtectSystem=strict`), i.e. its own mount namespace. Host mounts are
  expected to propagate in (the namespace is a slave of the host); confirm this
  on a fresh install.
- **Mounts persist** until reboot or `skybox unmount`. If pinned (see the
  export section) the unmount falls back to `umount -l`, which detaches the
  mount but does not release the processes still holding the old instance.

---

## Remove

```sh
sudo pacman -R opencode-skybox
```

Stops and disables the service, removes `/etc/opencode-agent` and the sidecar,
and removes the service account. The package dir `/var/lib/opencode-agent` is
kept (the agent home — config + credentials — and the coding root); clean it
deliberately with `sudo rm -rf /var/lib/opencode-agent`. Any live exports are
unmounted on reboot. A capability bridge you started is your process, not the
service: `pacman -R` does not stop it. It exits at logout/reboot, and with no
live export it can do nothing. Policy and rationale: D6.

VM data is also kept: `/var/lib/opencode-vm` (base image, overlays, serial
logs) and `~/.local/state/opencode-vm` (per-run keys, registry and lock). Run
`skybox vm down --all` before removing the package, then clean up deliberately
with `sudo rm -rf /var/lib/opencode-vm` and
`rm -rf ~/.local/state/opencode-vm`.

---

## Where the design lives

| File | Contents |
|---|---|
| `docs/decisions.md` | append-only `Dn` records: the choice, why, and what would change it |
| `docs/architecture.md` | component map: trust zones, crate graph, egress rules |
| `commitments.md` | work in flight, each with an exit condition |
| `docs/ideas/` | open questions, deleted once decided |
| `AGENTS.md` | conventions and invariants for anyone (or anything) changing this repo |
