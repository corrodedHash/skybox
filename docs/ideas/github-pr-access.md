# Idea: let the sandboxed agent see its PR via `gh`, and not much more

Status: **open — not implemented**. Written 2026-10-23 while evaluating whether
the agent can be given GitHub PR context at all.

This note is about **read** scope. Write actions — pushing a branch and opening
a PR — are a different problem because they need a credential that can *do*
something; D12 in `docs/decisions.md` and the README "Capabilities" section cover
the human-owned bridge that now handles them.

Question that started it: *can an agent in a skybox see the PR it is working on,
but not more, using the `gh` CLI?* Short answer: yes, but the thing that limits
"not more" is the **credential's scope**, not `gh` configuration.

## The constraint that decides everything

The agent runs arbitrary code. Any token placed in the sandbox — env var, `gh`
config, password file it can read — is fully usable by it (`curl -H
"Authorization: ..."` needs no `gh`). Therefore:

- A `gh` wrapper script, `gh` alias, or deny-by-default policy is a **guardrail**,
  not a boundary (same reasoning as the OpenCode `permissions` policy in
  `README.md` "Security model").
- Real limits come from GitHub-side scope (repo + permission), token lifetime,
  or a broker/proxy that holds the token and never hands it to the agent.

`gh` also refuses to run unauthenticated, even against public repositories
("You'll need to authenticate to run any commands in a given environment" —
GitHub CLI docs), so once `gh` is in the sandbox it needs *some* token.

## Options, by blast radius

| Variant | What the agent can reach | Effort |
|---|---|---|
| **A. Fine-grained PAT** — "Only select repositories" + `Pull requests: read` | every PR of those repos, for as long as the token lives | 5 min |
| **B. GitHub App + token broker** — installation token narrowed with `repositories=[X]` + `permissions={pull_requests: read}`, ≤ 1 h | one repo at a time, short-lived | ~an evening |
| **C. Filtering proxy** — `GH_HOST` + local CA + `HTTPS_PROXY`, allowlisting only `/repos/o/r/pulls/N*` | exactly that PR's API endpoints | ~a day, fiddly |
| **D. No token at all** — `skybox` snapshots the PR *as you* into the mount (`gh pr view --json …`, `gh pr diff`) | a static snapshot | 20 min |

Scoping facts (checked against the REST/CLI docs 2026-10-23):

- **GitHub has no per-PR permission.** Fine-grained PATs and Apps narrow to a
  *repository* + permission set. "Only PR N" is not expressible at the auth
  layer; only variant C enforces it.
- Fine-grained PATs against **org-owned** repos may need org-owner approval, and
  an org can disallow them outright. A GitHub App (B) is the org-friendly path.
- Installation access tokens accept `repositories`/`repository_ids` **and**
  `permissions` on creation, are capped at what the App was granted, and expire
  after 1 h. That is the best "not more" available without a proxy.
- `GH_TOKEN` takes precedence over stored credentials; `GH_CONFIG_DIR` pins the
  config location (useful for rotation).

## Fit with the current design

Two non-obvious interactions with the skybox split:

1. **The client's environment never reaches tool execution.** `skybox` execs the
   *human-side* `opencode` client; the shared **server** runs the tools. A
   per-project `GH_TOKEN` passed by `skybox` therefore does not become a
   per-project token for the agent. Anything in the unit env or the agent home
   is global to every mounted project and persists across sessions. Per-project
   scoping must be mount-aware (variant B), not client-env-aware.
2. **The export may already leak more than the token scopes.** The whole repo,
   `.git` included, is idmapped into the sandbox. If `git remote -v` embeds a
   token, or a credential helper/config lives in the tree, the agent already has
   it. Conversely, the PR **diff** needs no API at all (`git diff
   origin/main...HEAD`), so `Pull requests: read` covers the rest: title, body,
   reviews, comments, checks.

## Where variant A would plug in

Root-owned env file, read by systemd as root (the agent can read its own
environment anyway — it is its token):

```ini
# /etc/opencode-agent/github   root:root 0600
GH_TOKEN=github_pat_xxx
```

```ini
# /etc/systemd/system/opencode-agent.service.d/github.conf
[Service]
EnvironmentFile=/etc/opencode-agent/github
```

Alternative: the agent's own gh config, which keeps rotation in the agent home
(`/var/lib/opencode-agent/home/.config/gh`, inside `ReadWritePaths`):

```sh
sudo -u opencode-agent -H env GH_TOKEN=github_pat_xxx gh auth login --with-token
```

Packaging impact for A: add `gh` to `PKGBUILD` `depends` (possibly as an optdep
if access is optional); no `skybox` change.

## Recommendation / decision points

- **A now**, if the repos are personal and read-only access is enough.
- **B** if the repos are org-owned, or if short-lived + currently-mounted-only
  is wanted: a small root/host broker mints installation tokens narrowed to the
  repo(s) actually present under `/var/lib/opencode-agent/coding`, optionally
  gated on the PR whose head branch is checked out.
- **C** only if "no other PR of this repo" is a hard requirement. Costs: `gh`
  speaks HTTPS only (no Unix-socket support), so it needs a local CA trusted via
  `SSL_CERT_FILE` in the sandbox plus a proxy in the trust path.
- **D** if the goal is context, not live tooling — zero credentials in the
  sandbox, at the price of a static snapshot.

Open questions before choosing:

- [ ] Personal repos or org-owned (decides PAT vs GitHub App)?
- [ ] Read-only, or should the agent be able to comment / review / push? Write
      access widens the scope to `Contents`/`Pull requests: write` and is no
      longer "PR read".
- [ ] Is repo-level scoping acceptable, or must it be exactly one PR (variant C)?
- [ ] Attribution: the human's PAT (agent acts as you) vs a dedicated machine
      user / GitHub App (separate audit trail, independently revocable)?
