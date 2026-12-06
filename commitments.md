# Commitments

Work we have committed to shipping. Each item names its exit condition; **delete
the line when it is true**. A shrinking file is how you know it is being used;
git history is the record.

Anything without a test or a date is a wish, and wishes start as a question in
`docs/ideas/`, not here. Contract facts (paths, sidecar, mount mechanism) are in
`README.md`, and *why* is in `docs/decisions.md` — neither belongs here.

## `1.2.0-3` — install and acceptance pass

- [ ] Build `pkgrel 3` (`makepkg -f` in `packaging/`) and install the tarball on a
      fresh box, then:
      - unit active; `ls -l /run/opencode-agent/server.json` shows
        `opencode-agent agent-workspace` `0640`
      - `id -nG opencode-agent "$USER"` lists `agent-workspace` for both
      - `ls -ld /var/lib/opencode-agent{,/home,/coding}` → `root agent-workspace`
        `0750`, `opencode-agent opencode-agent` `0700`, `root agent-workspace`
        `0750`; `coding/worktrees` is `opencode-agent agent-workspace` `0750`
- [ ] In a project: `skybox` → one sudo prompt → mounted at
      `coding/<basename>`; **idmap both directions** (an agent-side file shows the
      agent's uid:gid; a file created there is stored as you); a second `skybox`
      prints "already mounted"; a second terminal joins the same server.
- [ ] Basename collision: two projects named `rust` → the second lands at
      `coding/rust-<sha256[:8]>`, and `skybox unmount` in each directory removes
      the right mount (D5). A project named `worktrees` or `.bridges` is hashed
      for the same reason.
- [ ] `pacman -U` over an old-layout install migrates `home` → `home/` before the
      service starts, and a re-run is a no-op.
- [ ] Reboot → `coding/` empty except the recreated `worktrees/`, `home/` intact.
- [ ] `pacman -R` → no processes, no `/etc/opencode-agent`, no sidecar; package
      dir kept (D6).

## `1.2.0-3` — agent capabilities

- [ ] In an exported repo, plain `skybox` creates no bridge and no
      `.bridges/` entry. `skybox --bridge` creates
      `coding/.bridges/<uid>/bridge-<pid>.sock` (`0660`, you:`agent-workspace`)
      and `origins/` (`0700`); `bridge.log` has no startup error.
- [ ] With the `skybox` MCP entry configured, `open_pr` on a `feat/` branch
      pushes it and returns a PR URL; a second call returns the same PR.
- [ ] `open_pr` refuses: a path that is not a live export; a prefixed branch
      that does not exist locally; the default branch; an existing remote
      branch at a different commit; a repository-local `url.*` rewrite; a URL
      that is not a GitHub SSH remote.
- [ ] Without a bridge (no `skybox --bridge` session), the shim still lists
      `open_pr` and answers "no skybox bridge" instead of failing the MCP
      server.
- [ ] `skybox unmount` removes the repository from the allowlist immediately;
      `open_pr` then refuses it even though the bridge keeps running.

## `1.3.0` — `skybox vm`

- [ ] `pacman -U` installs `/usr/bin/skybox-vm` on x86_64; `skybox vm --help`
      works with `opencode-agent.service` stopped.
- [ ] `skybox vm up --dry-run` prints the stage list; `skybox vm up` boots,
      `ssh vm` works, and `skybox vm down` removes the domain and run dir.
- [ ] `sudo -u opencode-agent skybox vm up` still fails at preflight (the
      sandbox has no `/dev/kvm` and no sudo).
- [ ] `pacman -R` leaves `/var/lib/opencode-vm` intact; the README's cleanup
      instructions remove it deliberately.

## `1.4.0` — explicit `skybox opencode`

- [ ] `skybox --help` works without the sidecar; `skybox --continue` is rejected
      with the `skybox opencode` hint instead of being forwarded.
- [ ] `skybox opencode --help` runs as `opencode-agent` with the service
      stopped; `skybox opencode mcp list` reads the agent's config, not the
      human's.
- [ ] `skybox opencode mcp add skybox --global -- /usr/bin/skybox-mcp` writes
      the entry to the agent's `opencode.json` (add `codemode: false` if
      wanted), and a running server reloads it.

## `1.6.0` — multiple VM runs

- [ ] Two `skybox vm up` calls with no `--port` get distinct ports and domains;
      `ssh vm-<id>` works for both, and `ssh vm` follows the newest.
- [ ] `skybox vm list` shows both; `skybox vm down <id>` removes only that
      guest's key and block; `skybox vm down --all` removes both.
- [ ] Stopping the newest run repoints `Host vm` at the remaining guest; with
      one run left, plain `skybox vm down` still resolves it.
- [ ] Two concurrent `up`s serialize on the state lock and neither loses the
      other's registry entry or ssh block.

## `1.7.0` — exports are listed and closed by name

- [ ] `skybox list` shows a mounted project's coding-root name and host source;
      an unmounted project is absent, and running it with no exports says so.
- [ ] `skybox unmount <name>`, `skybox unmount <agent-side path>` and
      `skybox unmount <host path>` all remove the same mount, including the
      hashed target on a collision; `skybox unmount` in the project directory
      still removes the cwd's export.
- [ ] A bare `skybox --unmount` is rejected with the `skybox unmount [project]`
      hint instead of doing anything.

## `1.9.0` — issue tools

- [ ] With `skybox --bridge` and the MCP entry configured, `list_issues` returns
      the exported repository's issues; `get_issue` returns one issue with its
      body and comments; `create_issue` returns the new issue URL.
- [ ] Each verb refuses a path that is not a live export; after `skybox unmount`
      all three refuse the repository; without a bridge the shim still lists
      them and answers "no skybox bridge".
- [ ] `create_issue` refuses a blank or multi-line title; `list_issues` refuses
      `state` outside open/closed/all and `limit` outside 1–100.

## `1.10.0` — explicit PR base

- [ ] With `skybox --bridge`, `open_pr` on `feat/child` with `base` set to an
      already-pushed `feat/parent` opens the PR against `feat/parent` (not the
      default branch); a second call with the same head and base returns the
      same URL.
- [ ] `open_pr` refuses an explicit base that does not exist on the recorded
      remote, one equal to `branch`, and a malformed base, without pushing the
      head; omitting `base` still targets the default branch.
- [ ] An open PR for the same head with a different base is not reused: the
      call creates (or finds) the PR for the requested base.

## `1.12.0` — PR updates and explicit grants

- [ ] `open_pr` on `feat/x` creates the branch and PR; a second call after a
      new local commit fast-forwards the same branch and returns the same PR
      URL. A branch whose remote head moved after the bridge pushed it is
      refused, and the push is never forced.
- [ ] `edit_pr` changes the title/body/base of a PR the bridge opened; it
      refuses a PR the bridge did not open, a closed/merged PR, and a
      cross-repository (fork) PR.
- [ ] `skybox allow-pr <number>` (and `--list` / `--remove`) grants, shows and
      revokes updates for that PR; after a grant the agent can `edit_pr` it and
      `open_pr` can fast-forward its head branch, including a branch without an
      agent prefix. The grant does not allow a force-push or the default
      branch, and removing it stops the next push. A grant for another
      repository's PR does not match.
- [ ] `edit_pr` refuses a `base` that does not exist on the recorded remote or
      equals the PR's head, without editing anything.
- [ ] The state directory is `$XDG_STATE_HOME/skybox` (`0700`, files `0600`);
      `coding/.bridges/` still holds only the sockets, origins and audit log.
      With no state directory, `open_pr` creates a new branch but refuses to
      update an existing one, and `edit_pr` is disabled.

## Untested paths

- [ ] **Mount propagation.** The unit runs in its own mount namespace; a
      host-side `skybox` mount must appear in the server's. Confirm on a fresh
      install — if it does not, that is a design bug, not a mapping bug.
- [ ] **`skybox` edge cases.** Leftover empty mountpoint dirs are reused rather
      than treated as collisions; `skybox unmount` from inside a directory that
      was mounted under a hashed target.

## Setup that is manual by design

- [ ] On a new install: deny-by-default `permissions` policy in
      `/var/lib/opencode-agent/home/.config/opencode/opencode.json`, and provider
      credentials via `skybox opencode auth login`. Not automated by the
      package — the policy is the guardrail and is meant to be read.
- [ ] If `open_pr` is wanted: `skybox --bridge`, `gh auth login` as yourself, an
      SSH `origin`, and the `skybox` MCP entry in the agent's `opencode.json`
      (`skybox opencode mcp add …`, manual like the policy).
