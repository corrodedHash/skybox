# Design

## Context

The `feat/pr-update` commit was written against the pre-2.0 model: the CLI
still resolved a sidecar, mount table, coding root, and `.bridges/<uid>`
origins directory; the bridge still read mountinfo and had no `--state-dir` for
session metadata. Containerized skybox (2.0/2.1) replaced those with rootless
Podman sessions, `record.json` as the authoritative exported-project allowlist,
host-only origin snapshots under `sessions/<session-id>/origins/`, per-session
bridge sockets, and a single `--state-dir <session-state-dir>` bridge flag.

The capability and provenance design from the old branch remains useful:
`open_pr` should only update branches it can prove it owns (by recorded last
push) or that the human explicitly granted, and `edit_pr` should be a fixed
verb scoped the same way. The port must fit that behavior into the 2.0 session
model without resurrecting retired sidecar/mountinfo/coding-root machinery or
weakening the session allowlist and recorded-remote checks.

## Goals / Non-Goals

**Goals:**

- Let `open_pr` fast-forward a branch the bridge last pushed and let the agent
  open/update PRs for existing branches the human explicitly grants.
- Add metadata-only `edit_pr` with closed fields, provenance checks, recorded-
  remote base validation, and stdin body delivery.
- Keep provenance and grants human-owned and revocable, durable across session
  unmount/recreate, and inaccessible to the container (only the bridge socket is
  mounted).
- Reuse the 2.0 CLI session records/origin snapshots for `skybox allow-pr`;
  keep the egress split (D14) and fixed-verb/argv-only rules (D12/D21/D22).

**Non-Goals:**

- Force-pushes or any history rewrite; allow-pr is non-force appends to one
  PR's head branch only.
- A repository-wide `gh pr edit`, `gh_api(args)`, or shell escape; comments,
  reviews, labels, assignees, or PR creation outside GitHub SSH remotes.
- Per-session identity or per-call approval prompts; under `keep-id` the
  bridge still cannot distinguish agent and human by uid, and the boundary is
  container mounts + bridge policy.
- Migrating or adopting pre-existing remote branches automatically.
- Changing session container mounts, image handling, VM behavior, or the
  session-state allowlist/record format.

## Decisions

### 1. A filesystem-only `skybox-state` crate under the skybox state root

Add `crates/skybox-state` with no process or network I/O. Records live under
`$XDG_STATE_HOME/skybox` (default `~/.local/state/skybox`), beside the existing
`sessions/<session-id>/` tree:

- `push/<owner>/<repo>/<sha256(branch)>.json` — the last bridge-pushed
  commit SHA;
- `pr/<owner>/<repo>/<number>.json` — the head branch of a PR the bridge
  opened;
- `allow/<owner>/<repo>/<number>.json` — explicit human grants.

Directories are `0700` and files `0600`; the root must be owned by the bridge
user, opened with `O_NOFOLLOW`, and writes are atomic temp-file + rename.
`lock_push` takes an exclusive `flock` per branch so `open_pr`'s
probe-push-record sequence is serialized. Names are validated (owner/repo
safely bounded; branch stored hashed rather than as a path); records are
re-parsed, key-matched, and fully validated on read so a corrupt/misplaced file
fails closed. All state operations, including `list_allow`, are relative to
opened directory fds with `O_NOFOLLOW`; `list_allow` scans only the allow tree,
reports corrupt entries as errors, and returns sorted records. The crate also
owns the shared host-side origin-snapshot reader used by the bridge and CLI,
so both apply the same symlink, regular-file, and recorded-source checks.

Keeping provenance outside `sessions/<session-id>/` makes it
repository/PR-scoped and durable: `skybox unmount` preserves state and `skybox
session delete` removes only the session tree, leaving grants/push provenance
for the same canonical project session created again. The entire state root is
already host-only and never mounted; the new records inherit that isolation.

### 2. Separate bridge path from session state: `--provenance-dir`

Under 2.0, `skybox-bridge --state-dir` already names the per-session host-only
directory containing `record.json`, `origins/`, `audit.log`, and bridge
files. Overloading that name in the old branch would collide. Add a distinct
optional `--provenance-dir <path>` flag (falling back to
`skybox_state::default_dir()` from the environment when omitted). The launcher
passes `Paths::provenance_root()` (`$XDG_STATE_HOME/skybox`) explicitly when
starting a session bridge; tests can pass a temp directory.

If the provenance directory is missing, unreadable, not owned by the user, or
corrupt/unopenable, the bridge logs a warning and runs with provenance disabled:
new-branch `open_pr` and the issue verbs still work; updating an existing
branch and `edit_pr` are refused. The bridge never creates the provenance
directory itself (`State::open`, not `open_or_create`); the launcher and
`skybox allow-pr` do. A failed push/PR record write also fails safe—the next
update sees a stale recorded SHA and refuses rather than adopting a branch.

### 3. `open_pr` update rules and the grant gate

The `open_pr` flow keeps the 2.0 order where possible: resolve `repo` via the
fresh session record and recorded origin; check git identity/url rewrites;
authenticate `gh`; resolve local ref/commit. It then:

1. Checks `check-ref-format --branch <branch>` and full lexical branch syntax
   before any remote probe uses the branch. The agent-prefix rule is applied
   later after a grant can exempt the branch.
2. Reads the default branch from the recorded remote with
   `git ls-remote --symref <remote-url> HEAD` and validates the symbolic result
   (`branch_name_is_safe`), never trusting the agent-writable local
   `refs/remotes/origin/HEAD`. Refuse pushing to the default branch.
3. Takes the per-branch push lock, then performs one authoritative
   `ls-remote` probe of the branch head and one push-record read under that
   lock. Authority is classified as new, bridge-owned (remote head matches the
   recorded SHA), granted, or unowned.
4. For a granted branch, looks up open same-repository PRs for that head branch
   with `gh pr list --head <branch> --state open --json
   number,headRefName,baseRefName,isCrossRepository`, requires the returned
   head to match and `isCrossRepository == false`, and keeps only numbers
   present in the `allow` state. If an explicit `base` was supplied it must
   match one granted PR's base; otherwise exactly one distinct granted base is
   required (ambiguity asks for `base`).
5. Applies `validate_granted_branch` (no agent-prefix requirement, still
   refuses default branch and `branch == base`) to granted heads; otherwise
   `validate_branch_with_ref_check` requires the usual prefix and base rules.
   The base (explicit or PR-derived or remote default) is validated normally;
   an explicit base or a granted PR's base must exist on the recorded remote
   before any push.
6. Rechecks the grant immediately before pushing a granted branch. It pushes
   only when the remote SHA differs from the local commit and authority is
   bridge-owned or granted; the push is always the existing non-force
   argv-only `skybox_egress::push`. An unowned existing branch is refused
   without pushing or creating a PR. If the branch is new, it pushes as before.
7. Records the pushed SHA only when the branch is bridge-owned (new or recorded
   SHA match) and never when authority came solely from a grant. A PR record
   is written when the bridge opens or finds the PR for a bridge-owned branch
   (or creates it); a granted PR that is no longer open refuses creating a
   duplicate PR. `open_pr` and `edit_pr` share one validated repository/remote
   helper and the same expanded remote URL.

### 4. `edit_pr`: fixed verb with closed fields and provenance

Add `EDIT_PR` to `skybox_types::CAPABILITIES` with `Field::PrNumber`, bounded
schema (`repo`, `number`, optional `title`/`body`/`base`, `additionalProperties:
false`), description naming `skybox allow-pr`, and non-read-only annotations.
The bridge dispatch handles `"edit_pr"` alongside `open_pr` and audits the
existing bounded `number`/`title`/`base` fields.

Validation mirrors `open_pr`: resolve export/origin from the session record;
parse the recorded GitHub SSH remote; enforce git identity and reject local
`url.*` rewrites before remote `ls-remote`; parse number/fields via
`skybox_policy::{parse_pr_number, require_edit_field, check_title, text_value,
validate_base_with_ref_check}`. Require either a recorded PR or a matching
allow grant. Run `gh pr view` and require the returned number to match, OPEN
state, same repository (`isCrossRepository == false`, refusing missing or
malformed values), valid head/url, and (when recorded) unchanged head. If
`base` is supplied, validate it is not the head and exists on the recorded
remote with `ls_remote_branch_at`; then run `gh pr edit` with title as argv,
body via stdin (`--body-file -`), base as argv. Return `{number, url}`; the PR
record stores only owner/repo/number/head, so no post-edit mutation is needed.

### 5. CLI `skybox allow-pr` uses the 2.0 session model

Add `is_allow_pr_command` dispatch before normal launch handling and implement
the subcommand against `Paths`, `session::list_records`, `session::find_session`
and the session's `origins/<export-name>` snapshot:

- `skybox allow-pr <number> [project]` writes an allow record for the
  repository parsed from the resolved session's recorded origin; `project`
  defaults to cwd resolution using the same selectors as `unmount`/`session
  delete` (session id, project path/subdirectory, unambiguous basename).
- `--list [project]` lists sorted `owner/repo#N` grants, optionally filtered
  by the resolved project's repository.
- `--remove <number> [project]` removes the grant; without a project it uses
  the current session when resolvable, otherwise falls back to the unique
  grant with that number and reports ambiguity listing repositories; nothing
  changes on errors.
- Malformed numbers, unknown/ambiguous targets, missing session/origin
  snapshots, and corrupt state exit non-zero with a diagnostic. The command
  parses into a typed action (list/grant/remove) so flag conflicts and stray
  positionals are rejected rather than reinterpreted. The command needs no
  Podman/container and works after a prior `skybox` launch created the session
  record/origin snapshot (even if the bridge is stopped).

Bridge startup arguments add `--provenance-dir <Paths::state_home/skybox>` next
to the existing `--state-dir <session_state_dir>`; update `bridge_launch_args`
and container-session tests accordingly. No new state mount is added to any
container.

### 6. Policy, types, egress, and docs placement

- `skybox_policy`: add `pr.rs` (`parse_pr_number`, `require_edit_field`),
  `pull_request_number` in `text.rs`, `UpdatePrPlan` in `plan.rs`, and
  `validate_granted_branch` in `branch.rs`; re-export in `lib.rs` (without
  resurrecting the removed `mountinfo` module). `MAX_ISSUE_NUMBER` is already
  in `skybox_types::limits`; reuse it for PR numbers.
- `skybox_egress`: add `ls_remote_default(top, remote)`,
  `ls_remote_branch_at(top, remote, branch)`, `pr_list_head(remote, branch)`,
  `pr_view(remote, number)`, and `pr_edit(&UpdatePrPlan)` with fixed argv and
  body on stdin. Extend fake-tool egress tests.
- `scripts/check-egress`: include `skybox-state` in the no-egress/no-process
  checks and assert `skybox-mcp` does not link it; only `skybox-bridge` links
  `skybox-egress`.
- Docs: update README capabilities/`allow-pr`/security state, AGENTS
  invariants (fixed verb list, provenance state path, never mounted), and
  openspec config context. The old `commitments.md`, `docs/decisions.md`, and
  `docs/architecture.md` were retired by the OpenSpec migration; do not bring
  them back or edit archived baseline decisions. This change's design carries
  the D24 rationale. Bump the product version to `2.2.0` with
  `mise run release --pkgver 2.2.0` (this is a behavior feature, not docs-only).

## Alternatives considered

- **Literal `git rebase` of `feat/pr-update` onto main.** Rejected: it conflicts
  with the rewritten CLI/bridge, references removed sidecar/mountinfo/coding-
  root APIs, overloads `--state-dir`, and resurrects retired docs. Porting the
  independent crates/modules and rewriting the integration is smaller and
  preserves the 2.0 invariants.
- **Per-session grants/provenance under `sessions/<id>/`.** Rejected: unmount
  recreates containers and explicit session deletion would silently drop
  authority/provenance for a PR that still exists on GitHub; branch/PR ownership
  is a property of the repository/remote PR, not a container session. The state
  root is already host-only and the session bridge still gates by its own
  recorded allowlist and origin snapshot.
- **Overload the existing bridge `--state-dir`.** Rejected: 2.0 already uses it
  for the session record/origins/audit directory; conflating global provenance
  with per-session state confuses ownership and breaks session deletion.
- **Store provenance in `record.json` or the project `.git`.** Rejected:
  `record.json` is the launcher's allowlist/session metadata with a versioned
  format and is removed with the session; `.git` is inside the agent-writable
  export and can be forged. A separate human-owned crate gives strict
  permissions and O_NOFOLLOW handling.
- **Adopt any existing remote branch at the local commit or any descendant.**
  Rejected: that would let the agent append to a human branch without a grant.
  Only a recorded bridge push or an explicit grant authorizes an update; a
  branch at the same commit with no push performs no write.
- **Make a granted branch bridge-owned.** Rejected: revoking the grant would
  leave a push record behind, so `--remove` would not actually remove push
  authority. Grants are rechecked under the lock on every push.
- **Rely on local `origin/HEAD` for the default branch.** Rejected: it is inside
  the exported `.git` and agent-writable; use the recorded remote's `HEAD`
  symref.
- **Add `gh_api(args)`, `git(args)`, a shell, or force-push flag.** Rejected by
  D12/D14/D21; fixed verbs, closed schemas, argv-only execution, and non-force
  pushes are the reviewable boundary. Per-call approval would need a TTY the
  detached bridge does not have.

## Risks / Trade-offs

- **State root shares `$XDG_STATE_HOME/skybox` with sessions.** The root is
  private (`0700`) and all new child directories/files are restricted; session
  listing only scans `sessions/`, and `session delete` does not touch
  `push`/`pr`/`allow`. Document that deleting a session leaves repository PR
  provenance/grants until manually removed or revoked.
- **A granted branch's push authority is only as fresh as the lock-protected
  grant check.** The branch probe and grant lookup happen under the per-branch
  push lock, and the grant is re-read immediately before the push; revocation
  during an in-flight push cannot undo a completed remote push, same as any
  remote write.
- **Bridge runs as the human.** A bug or compromised bridge process has the
  human's authority; keep schemas closed, keep body/title/base argv-safe, and
  keep `skybox-state` small and filesystem-only.
- **`keep-id` fail-open remains accepted.** A container escape is already the
  human user and could read host state/credentials; provenance prevents the
  sandboxed agent from granting itself authority via mounted paths, not a host
  escape. Reopen if option C/distinct uid or GitHub per-PR credentials arrive.
- **Pre-existing PRs need a human grant.** Branches pushed before this version
  have no push record and are not adopted; the diagnostic tells the human to
  use `skybox allow-pr` or push a new branch.

## Superseded / narrowed decisions

- **D12/D21 narrowed:** the fixed verb set gains `edit_pr`; the same
  human-owned bridge, closed argument validation, argv-only execution,
  session-record allowlist, recorded-origin check, and socket-only exposure
  remain.
- **D22 stands:** optional `base` behavior for `open_pr` is unchanged; the same
  recorded-remote existence and `base != head` checks apply to `edit_pr`.
- **D24 (recorded here, replacing the retired decisions file):** PR updates are
  scoped by bridge push provenance or explicit durable human grants in
  `$XDG_STATE_HOME/skybox` (`push`/`pr`/`allow`); every push is non-force; a
  granted branch is not bridge-owned; default branch comes from the recorded
  remote; state is host-only and never mounted.
- **D14/D17/D2/D8/D11/D15/D18 and containerized-skybox invariants stand.**
