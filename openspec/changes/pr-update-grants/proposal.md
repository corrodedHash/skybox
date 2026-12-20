# Proposal

## Why

The bridged `open_pr` verb only creates a branch and can never update it: a
second call after a new local commit is refused because the branch already
exists on the remote at a different commit. The agent also cannot correct a
pull request's title, body, or base, even for a PR the bridge itself opened.

The old `feat/pr-update` branch implemented branch updates, `edit_pr`, and an
explicit human grant (`skybox allow-pr`) on the pre-2.0 OS-user/mount-table
architecture. This change ports that design onto the containerized session
model: the bridge keeps its session-scoped socket, `record.json` allowlist,
and recorded-origin snapshot, while durable provenance and grants live in
human-owned host state separate from session state.

## What Changes

- Add the fixed capability verb `edit_pr(repo, number, title?, body?, base?)`
  for metadata-only edits of a PR the bridge opened or the human explicitly
  granted. It refuses closed, fork, unrecorded, and ungranted PRs, validates
  `base` against the recorded remote and the PR head, sends the body on stdin,
  and returns `{"number": N, "url": "https://github.com/…/pull/N"}`.
- Extend `open_pr` so it may fast-forward an existing remote branch whose head
  is still the commit the bridge last pushed, or the head of an open PR the
  human granted with `skybox allow-pr`. Every push stays non-forced. A granted
  branch may omit the agent branch prefix, is refused for the default branch or
  its own base, and is deliberately not recorded as bridge-owned, so revoking
  the grant removes push authority on the next call.
- Read the remote default branch from `git ls-remote --symref <recorded-remote>
  HEAD`, never from the export's agent-writable `origin/HEAD`.
- Add `skybox allow-pr <number> [project]`, `skybox allow-pr --list`, and
  `skybox allow-pr --remove <number> [project]`. Project resolution uses the
  2.0 session records and recorded-origin snapshots; grants are durable and
  repository-scoped (`owner/repo#N`), not tied to a session or bridge process.
- Add a filesystem-only `skybox-state` crate for human-owned push, PR, and
  allow records under `$XDG_STATE_HOME/skybox/{push,pr,allow}` (directories
  `0700`, files `0600`, `O_NOFOLLOW`, atomic writes, per-branch push lock).
- Add a bridge `--provenance-dir <path>` option, distinct from the existing
  `--state-dir <session-state-dir>` option. The launcher passes the skybox state
  root explicitly; if provenance state is unavailable, `open_pr` can still
  create a new branch and issue verbs work, while existing-branch updates and
  `edit_pr` are refused/disabled.
- Add `skybox_policy` PR-edit and granted-branch helpers, `Field::PrNumber` and
  the `EDIT_PR` manifest entry in `skybox_types`, and the corresponding
  `skybox_egress` argv-only functions (`pr_view`, `pr_edit`, `pr_list_head`,
  `ls_remote_branch_at`, `ls_remote_default`). `scripts/check-egress` guards
  the new crate and its dependency direction.
- Bump the product version to `2.2.0` and update README, AGENTS invariants,
  `openspec/config.yaml`, and the `skybox` capability delta.

**Supersedes/narrows:** narrows D12/D21's fixed-verb list by adding `edit_pr`
under the same closed-schema, argv-only, recorded-allowlist/remote model, and
extends D22's base validation to PR edits. Container sessions, the session
record allowlist, recorded-origin snapshots, socket-only bridge exposure, the
`keep-id` same-uid limitation, D14's egress split, D17's version source,
D2's no-W^X rule, and VM behavior stand. **Out of scope:** force-pushes, editing
arbitrary PRs or repositories, comments/reviews/labels/assignees, PR creation
on non-GitHub remotes, per-session identity, grant expiry, and per-call approval
prompts. Branches pushed before provenance existed are not adopted
automatically; grant the PR or push a new branch.

## Capabilities

### Modified Capabilities

- `skybox`: bridged capabilities gain the fixed `edit_pr` verb, provenance-
  scoped PR branch updates, explicit human grants via `skybox allow-pr`, and
  human-owned host-only provenance state. Existing `open_pr` base behavior,
  issue verbs, session allowlist, and recorded-remote checks remain.

## Impact

- **Code:** new `crates/skybox-state`; `crates/skybox-policy` (`branch`, `pr`,
  `text`, `plan`, `lib`); `crates/skybox-types` (`EDIT_PR`, `Field::PrNumber`);
  `crates/skybox-egress` (PR view/edit/list-by-head and remote probes);
  `crates/skybox-bridge` (dispatch, `open_pr` updates, `edit_pr`, provenance
  state, tests); `crates/skybox-cli` (`allow-pr`, bridge launch arguments and
  tests); `crates/skybox-mcp` manifest test; workspace `Cargo.toml`/`Cargo.lock`
  and `scripts/check-egress`.
- **State and security:** new host-only `$XDG_STATE_HOME/skybox/{push,pr,allow}`
  records alongside `sessions/<session-id>/`; never mount provenance or session
  state into the container. No change to container mounts, credentials, or
  egress authority.
- **Docs/release:** README capability and security sections, AGENTS invariants,
  `openspec/config.yaml` context, this change's design/spec delta, and version
  `2.2.0` with refreshed `packaging/PKGBUILD` checksums/pkgrel. The retired
  `commitments.md`/`docs/decisions.md`/`docs/architecture.md` files are not
  resurrected; D24 lives in this change's design.
