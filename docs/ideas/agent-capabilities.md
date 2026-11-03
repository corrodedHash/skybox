# Idea: give the agent capabilities through a human-owned bridge

Status: **open — design only, not implemented**. Written 2026-11-03.

Question that started it: *the agent can edit an exported repository, but it
cannot push the result or open a pull request. How do we grant that — and similar
write actions — without putting a credential inside the sandbox?*

## The constraint that decides the shape

The agent runs arbitrary code. Anything reachable from its uid is fully usable by
it: a token in an environment variable, a `gh` config, or a file it can read is
not scoped by a wrapper — `curl -H "Authorization: ..."` needs no `gh`. Wrappers,
aliases and OpenCode permission rules are therefore guardrails, not boundaries
(the same argument as `README.md` "Security model"). Real limits must come from
the credential's reach (GitHub-side scope), its lifetime, or from keeping it out
of the sandbox entirely.

## What "open a PR" decomposes into

| Step | GitHub permission | Notes |
|---|---|---|
| `git push origin <branch>` | `Contents: write` | repository-wide; also allows force-push, branch/tag deletion, releases |
| `gh pr create` | `Pull requests: write` (+ `Contents: read`) | only works once the head branch exists on the remote |

PR creation does not need `Contents: write`; pushing does. That leaves two
levers: narrow the token to PR-write and let the human (or a host process) push,
or keep every credential on the host and expose only the *action*.

## The proposal: split the client across the boundary

```
opencode server (opencode-agent)
  └─ tool call: open_pr(repo, branch, title, body)
        │ stdio, JSON-RPC
        ▼
  skybox-mcp                     (opencode-agent — inside the boundary)
        │ Unix socket, SO_PEERCRED
        ▼
  skybox bridge                  (you — started by `skybox` or systemd --user)
        │ policy: live mount? non-default branch? no force?
        │ exec:  git push origin <branch>; gh pr create …
        ▼
     GitHub                      (your gh auth / your ssh alias)
```

Two rules carry the design:

1. **The MCP server is untrusted transport.** It runs as `opencode-agent`, the
   agent can replace or bypass it, and it must contain no credentials and no
   policy. All authority and validation live in the bridge.
2. **The bridge is not a `gh` passthrough.** It exposes narrow verbs
   (`open_pr`, maybe later `pr_view`, `pr_comment`), each with its own
   validation. `gh_api(args)` would hand the agent your token with extra steps.

The shim must answer MCP `initialize` and `tools/list` on its own and connect to
the bridge lazily on `tools/call`. OpenCode spawns local MCP servers when the
*server* starts, which may precede any `skybox` session; a shim that cannot
connect at startup would advertise nothing for the rest of the session. It should
return a clean error ("no skybox bridge for this session") when the socket is
absent. This is why a bare `socat STDIO UNIX-CONNECT:…` is not enough.

## Why this fits the rest of the design

- **D1 holds.** The boundary stays the OS user plus the export; the bridge adds a
  second OS-user boundary (yours) rather than a root service. The agent gains an
  *ability*, not an identity: nothing it can read from the bridge lets it act
  outside the tool.
- **The mount table is the allowlist.** `skybox` needs root to create a mount and
  the agent holds no capabilities, so the set of live bind mounts under
  `coding/` is a trustworthy record of what you exported. The bridge reads
  `/proc/self/mountinfo` as you — no registration protocol, no state file, and
  `--unmount` removes a repo from the allowlist for free. It should also require
  the bind source to be owned by its own uid, so one human's bridge cannot act
  on another's export.
- **The `github:` problem disappears.** The remotes are SSH aliases from *your*
  `~/.ssh/config` (`github:owner/repo.git`), which the sandbox cannot resolve
  (`Could not resolve hostname github`). The bridge pushes from the source path
  with your environment, so `git push` and `gh` behave as they do in your shell.
  It should still derive `owner/repo` from `remote.origin.url` and pass
  `--repo` explicitly, because `gh` does not interpret ssh aliases.
- **The client environment never reaches tool execution**, so this cannot be an
  environment variable passed by `skybox`; it has to be a process you own.

## The socket and the trust boundary

- MCP over a Unix socket, not TCP. `PrivateTmp=true` hides the host's `/tmp`
  from the service, so the socket must live under the shared coding root:
  `coding/.bridges/`, created once by `skybox` in the same sudo window as the
  mount (`install -d -m 0750 -o <you> -g agent-workspace`). You own it; the agent
  traverses as group. The socket is `0660`.
- The bridge checks `SO_PEERCRED` on every connection and accepts only
  `opencode-agent`'s uid. Other local users get nothing.
- A stale socket path is harmless (connection refused); the next start replaces
  it. The agent can unlink it through the mount — that is self-DoS, and a
  listener it puts there only talks to itself.

## Lifecycle

- `skybox` ensures the bridge is running before `exec opencode` (detached child,
  pidfile in `coding/.bridges/`).
- The bridge re-reads the mount table per call (or watches it), so mounts and
  unmounts take effect without a registration step.
- Default lifetime is the session: closing your TUI, or logging out, ends the
  capability. For 24/7 autonomy, run it as `systemd --user`; the only extra work
  is arranging `SSH_AUTH_SOCK` (a session child inherits it for free).

## The tool surface is the capability surface

Start with one verb:

```
open_pr(repo, branch, title, body) -> {"url": "..."}
```

The bridge:

1. resolves `repo` (the agent-side path) to a live mount's source, via the
   shared git dir for linked worktrees, and rejects anything not under one;
2. derives `owner/repo` from that source's `remote.origin.url` and refuses
   non-GitHub remotes;
3. verifies `branch` exists, is not the default branch, matches an allowed
   prefix, and (by default) does not already exist on the remote;
4. runs `git -C <source> push origin <branch>` — argv, no shell, no `--force`,
   `GIT_TERMINAL_PROMPT=0`;
5. runs `gh pr create --repo <owner/repo> --head <branch> --base <default>
   --title <title> --body-file -` with bounded title/body.

Do not add `gh_api(args)` or `git(args)`. The agent can already execute
arbitrary code *inside* the sandbox; the bridge must not lend it arbitrary
execution *outside* it. Every string it receives is untrusted: pass it as an
argv element, never through a shell, and cap its length.

Reads are a separate decision. A `Pull requests: read` credential is harmless
enough to keep in the sandbox (see `github-pr-access.md`), so `pr_view` need not
cross the bridge. If it does, it is one more narrowly validated verb.

## What the bridge can and cannot scope

| Scope | Enforced by | Boundary? |
|---|---|---|
| Which repositories | the mount table, filtered to sources owned by the bridge's user; mounting needs root | yes — the agent cannot add a mount |
| Which branches | bridge policy: non-default, allowed prefix, no force, no fast-forward of an existing remote branch | guardrail — the agent controls the commits |
| Branch content | nothing in the bridge | no — branch protection and CI belong to the remote |
| Which agent or session | nothing: every session runs as `opencode-agent` and can call the socket directly | no |
| Which human | each bridge is limited to its owner's sources, but a shared agent uid can call every running bridge | no — the agent gets the union |

The last three rows are the important limits. A per-agent or per-session token is
not a boundary: the shim and the agent share a uid, so the agent can read the
shim's secret (`/proc/<pid>/environ`) or connect to the socket itself. OpenCode's
per-agent `tools`/`permission` settings can hide a tool from an agent, but that
is a guardrail like the rest of the permissions policy.

Real per-agent scoping needs a separate OS user — and therefore a separate
server, config and coding root — per capability set, the direction in
`containers-vs-os-user.md`. The bridge is compatible with that: each bridge would
carry its own mount allowlist. Within one sandbox, the practical controls are to
export only the repositories the task needs, unmount when done, keep the default
branch protected, and let the bridge create new branches rather than update
existing ones.

## Failure modes this does not fix

- `Contents: write` lets the agent push code that CI runs. On a repository whose
  workflows expose secrets to same-repo `pull_request` runs, that is a path to
  exfiltration. The bridge does not solve it; branch protection, secret scoping
  and `Workflows` permissions do.
- The bridge runs with your full authority. A bug in its argument handling is a
  real escalation across the boundary, so its code must stay small, argv-only,
  and free of shell interpolation.
- The agent can push any allowed branch, including one that already exists on the
  remote. Prefix policy limits the blast radius, not the content.

## Alternatives considered

| Variant | Credential lives in | Reach | Effort | Why not (yet) |
|---|---|---|---|---|
| Fine-grained PAT | agent home | selected repos, until revoked | minutes | permanent, exfiltratable, repo-wide write; guardrail only |
| GitHub App + root broker | agent home (minted) | mounted repos, ≤ 1 h | an evening | still a token in the sandbox; root service at rest |
| Root path unit + spool | host (root) | branch allowlist | a day | root daemon, request-file protocol, no human presence for confirmation |
| `skybox pr` by hand | host (you) | one PR at a time | minutes | no autonomy |
| **Human-owned bridge** | host (you) | the verbs you expose, the mounts you exported | a day | new socket/MCP code; session-bound by default |

The root broker (variant C) is the closest relative. The bridge matches its
allowlist — live mounts — without root, and can prompt when it matters. The root
broker only wins if the agent must act while you are logged out, which is a
strange requirement on a personal box.

## Open questions

- [ ] One bridge per user, or one per mount? Per user keeps one MCP endpoint and
      one socket; per mount gives per-repo lifetime. The mount table makes per
      user cheap.
- [ ] Session child or `systemd --user`? The child inherits `SSH_AUTH_SOCK` and
      your `gh` environment; the unit survives closing the TUI but needs the
      agent socket arranged.
- [ ] Branch policy: prefix allowlist (`feat/`, `fix/`, `docs/`, …), only
      branches checked out in a worktree under `coding/worktrees/`, only new
      remote branches (so the bridge can never fast-forward someone else's), or
      a `--confirm` prompt that shows the commits before pushing?
- [ ] `open_pr` only, or also `pr_comment`, `pr_review`, `merge`? Every verb is a
      new policy decision; start with the smallest.
- [ ] Attribution: your identity, or a dedicated machine account / App token
      held by the bridge? The shape does not change; only whose token it is.
- [ ] Shim implementation: a small dependency-free Python (or Go) stdio MCP
      server that advertises the tools statically and forwards lazily. It should
      be the only MCP implementation on the agent side, and contain no policy.
- [ ] Socket directory: `coding/.bridges/` (one extra sudo, shared by all
      sessions) or `<source>/.git/skybox-mcp.sock` (no sudo, per repo, invisible
      to git)? The latter yields one socket per repo but no shared writable dir.

## What would change it

- OpenCode grows native per-session tool injection or host-socket MCP, deleting
  the shim.
- The policy surface grows to the point where the bridge is a CI-like service;
  then a root broker or a GitHub App is simpler.
- If no one wants interactive confirmation and 24/7 autonomy is required, the
  session boundary loses value and the root broker becomes competitive.

## If accepted

Becomes a `Dn` in `docs/decisions.md`; this file is deleted. Packaging impact
when it ships: `gh` (optdep), `python` or a compiled shim (dep), a `skybox`
change to start the bridge, an MCP entry in the agent's `opencode.json` (manual,
like the permissions policy), and a README "Capabilities" section. Docs-only
until then, so no version bump.
