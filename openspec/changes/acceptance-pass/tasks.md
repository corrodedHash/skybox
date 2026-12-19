# Tasks

## 1. `1.2.0-3` — install and acceptance pass

- [ ] 1.1 Build `pkgrel 3` (`makepkg -f` in `packaging/`) and install the tarball on a fresh box, then verify the unit is active and `ls -l /run/opencode-agent/server.json` shows `opencode-agent agent-workspace` `0640`
- [x] 1.2 Verify `id -nG opencode-agent "$USER"` lists `agent-workspace` for both
- [x] 1.3 Verify `ls -ld /var/lib/opencode-agent{,/home,/coding}` gives `root agent-workspace` `0750`, `opencode-agent opencode-agent` `0700`, `root agent-workspace` `0750`; and `coding/worktrees` is `opencode-agent agent-workspace` `0750`
- [ ] 1.4 In a project, verify `skybox` gives one sudo prompt, mounts at `coding/<basename>`, idmaps both directions (an agent-side file shows the agent's uid:gid; a file created there is stored as you); a second `skybox` prints "already mounted"; a second terminal joins the same server
- [ ] 1.5 Verify basename collision: two projects named `rust` put the second at `coding/rust-<sha256[:8]>`, and `skybox unmount` in each directory removes the right mount (D5); a project named `worktrees` or `.bridges` is hashed for the same reason
- [ ] 1.6 Verify `pacman -U` over an old-layout install migrates `home` → `home/` before the service starts, and a re-run is a no-op
- [ ] 1.7 Verify after a reboot `coding/` is empty except the recreated `worktrees/`, and `home/` is intact
- [ ] 1.8 Verify `pacman -R` leaves no processes, `/etc/opencode-agent`, or sidecar; the package dir is kept (D6)

## 2. `1.2.0-3` — agent capabilities

- [ ] 2.1 In an exported repo verify plain `skybox` creates no bridge and no `.bridges/` entry; `skybox --bridge` creates `coding/.bridges/<uid>/bridge-<pid>.sock` (`0660`, you:`agent-workspace`) and `origins/` (`0700`); `bridge.log` has no startup error
- [ ] 2.2 With the `skybox` MCP entry configured, verify `open_pr` on a `feat/` branch pushes it and returns a PR URL; a second call returns the same PR
- [ ] 2.3 Verify `open_pr` refuses a path that is not a live export, a prefixed branch that does not exist locally, the default branch, an existing remote branch at a different commit, a repository-local `url.*` rewrite, and a URL that is not a GitHub SSH remote
- [x] 2.4 Without a bridge (no `skybox --bridge` session), verify the shim still lists `open_pr` and answers "no skybox bridge" instead of failing the MCP server
- [ ] 2.5 Verify `skybox unmount` removes the repository from the allowlist immediately; `open_pr` then refuses it even though the bridge keeps running

## 3. `1.3.0` — `skybox vm`

- [ ] 3.1 Verify `pacman -U` installs `/usr/bin/skybox-vm` on x86_64 and `skybox vm --help` works with `opencode-agent.service` stopped
- [ ] 3.2 Verify `skybox vm up --dry-run` prints the stage list; `skybox vm up` boots, `ssh vm` works, and `skybox vm down` removes the domain and run dir
- [x] 3.3 Verify `sudo -u opencode-agent skybox vm up` still fails at preflight because the sandbox has no `/dev/kvm` and no sudo
- [ ] 3.4 Verify `pacman -R` leaves `/var/lib/opencode-vm` intact; the README cleanup instructions remove it deliberately

## 4. `1.4.0` — explicit `skybox opencode`

- [ ] 4.1 Verify `skybox --help` works without the sidecar and `skybox --continue` is rejected with the `skybox opencode` hint instead of being forwarded
- [ ] 4.2 Verify `skybox opencode --help` runs as `opencode-agent` with the service stopped and `skybox opencode mcp list` reads the agent's config, not the human's
- [ ] 4.3 Verify `skybox opencode mcp add skybox --global -- /usr/bin/skybox-mcp` writes the entry to the agent's `opencode.json` (add `codemode: false` if wanted), and a running server reloads it

## 5. `1.6.0` — multiple VM runs

- [ ] 5.1 Verify two `skybox vm up` calls with no `--port` get distinct ports and domains; `ssh vm-<id>` works for both, and `ssh vm` follows the newest
- [ ] 5.2 Verify `skybox vm list` shows both; `skybox vm down <id>` removes only that guest's key and block; `skybox vm down --all` removes both
- [ ] 5.3 Verify stopping the newest run repoints `Host vm` at the remaining guest; with one run left, plain `skybox vm down` still resolves it
- [ ] 5.4 Verify two concurrent `up`s serialize on the state lock and neither loses the other's registry entry or ssh block

## 6. `1.7.0` — exports are listed and closed by name

- [ ] 6.1 Verify `skybox list` shows a mounted project's coding-root name and host source; an unmounted project is absent, and running it with no exports says so
- [ ] 6.2 Verify `skybox unmount <name>`, `skybox unmount <agent-side path>` and `skybox unmount <host path>` all remove the same mount, including the hashed target on a collision; `skybox unmount` in the project directory still removes the cwd's export
- [x] 6.3 Verify a bare `skybox --unmount` is rejected with the `skybox unmount [project]` hint instead of doing anything

## 7. `1.9.0` — issue tools

- [ ] 7.1 With `skybox --bridge` and the MCP entry configured, verify `list_issues` returns the exported repository's issues, `get_issue` returns one issue with its body and comments, and `create_issue` returns the new issue URL
- [ ] 7.2 Verify each issue verb refuses a path that is not a live export; after `skybox unmount` all three refuse the repository; without a bridge the shim still lists them and answers "no skybox bridge"
- [ ] 7.3 Verify `create_issue` refuses a blank or multi-line title and `list_issues` refuses `state` outside open/closed/all and `limit` outside 1–100

## 8. `1.10.0` — explicit PR base

- [ ] 8.1 Verify with `skybox --bridge` that `open_pr` on `feat/child` with `base` set to an already-pushed `feat/parent` opens the PR against `feat/parent` (not the default branch); a second call with the same head and base returns the same URL
- [ ] 8.2 Verify `open_pr` refuses an explicit base that does not exist on the recorded remote, one equal to `branch`, and a malformed base, without pushing the head; omitting `base` still targets the default branch
- [ ] 8.3 Verify an open PR for the same head with a different base is not reused: the call creates (or finds) the PR for the requested base

## 9. Untested paths

- [x] 9.1 **Mount propagation.** Confirm on a fresh install that a host-side `skybox` mount appears in the unit's mount namespace; if it does not, that is a design bug, not a mapping bug
- [ ] 9.2 **`skybox` edge cases.** Verify leftover empty mountpoint dirs are reused rather than treated as collisions, and `skybox unmount` from inside a directory that was mounted under a hashed target

## 10. Setup that is manual by design

- [ ] 10.1 On a new install, verify the deny-by-default `permissions` policy in `/var/lib/opencode-agent/home/.config/opencode/opencode.json` and provider credentials via `skybox opencode auth login` are configured (not automated by the package)
- [ ] 10.2 If `open_pr` is wanted, verify `skybox --bridge`, `gh auth login` as yourself, an SSH `origin`, and the `skybox` MCP entry in the agent's `opencode.json` (`skybox opencode mcp add …`, manual like the policy) are set up
