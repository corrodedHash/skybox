# Spec Delta

## MODIFIED Requirements

### Requirement: Human-bridged capabilities only

The system SHALL expose GitHub write actions only through the human-owned `skybox-bridge`, using a credential-free `skybox-mcp` shim in the container and fixed validated verbs over a session-scoped Unix socket. Only the bridge socket is exposed to the container; the allowlist comes from the human launcher's record of the session's exported project(s), and the remote is snapshotted on the host at launch. The fixed verbs SHALL be `open_pr`, `edit_pr`, `list_issues`, `get_issue`, and `create_issue`.

#### Scenario: No capability without a bridge
- **WHEN** no `skybox --bridge` session bridge is running
- **THEN** the agent-facing MCP shim still advertises the capability tools including `edit_pr` and answers a capability call with a no-bridge error instead of failing the MCP server.

#### Scenario: Export allowlist and recorded remote
- **WHEN** the agent invokes a capability verb
- **THEN** the bridge resolves `repo` against the human launcher's recorded exported project(s) for that session, accepts subdirectories, rejects paths outside them (including session worktrees), and rejects any remote that does not match the `remote.origin.url` snapshot taken on the host at session launch.

#### Scenario: Socket-only bridge exposure
- **WHEN** a session container is created with a bridge
- **THEN** only the session's bridge socket is exposed inside the container, the bridge's session state, provenance state, origin snapshots, and audit log remain on the host outside the container mounts, and one bridge/socket belongs to that session.

#### Scenario: Fixed verbs and argv-only execution
- **WHEN** the agent calls `open_pr`, `edit_pr`, `list_issues`, `get_issue`, or `create_issue`
- **THEN** the bridge validates the fixed verb's arguments, rejects unknown verbs or unsafe values, and invokes `git`/`gh` with an argument vector and no shell.

#### Scenario: Open pull request validation
- **WHEN** the agent calls `open_pr`
- **THEN** the branch must exist locally, differ from the default branch read from the recorded remote, and any optional `base` must be a valid existing remote branch different from `branch`. A new branch must use an allowed prefix (`feat/`, `fix/`, `docs/`, `chore/`, `refactor/`, `test/`, `perf/`, `build/`, `ci/`, or `style/`); the prefix rule does not apply to the head of a granted PR. A branch already on the remote may be updated only when its remote head is the commit the bridge last pushed or the head of an open PR the human granted; every push is non-forced and an ungranted branch at a different commit is refused without pushing.

#### Scenario: Edit pull request validation
- **WHEN** the agent calls `edit_pr`
- **THEN** `number` is a positive integer and at least one of `title`, `body`, or `base` is supplied; `title` is a single non-blank bounded line, `body` is bounded Markdown sent on stdin, and `base` is a valid branch on the recorded remote that differs from the PR's head. The bridge refuses a PR it did not open and the human did not grant, a closed or merged PR, a fork/cross-repository PR, or one whose recorded head changed, without editing anything; it returns `{"number": N, "url": "…"}`.

#### Scenario: Issue verbs are bounded
- **WHEN** the agent calls `list_issues`, `get_issue`, or `create_issue`
- **THEN** `list_issues` bounds `state` to open/closed/all and `limit` to 1–100, `get_issue` requires a valid issue number, and `create_issue` requires a single non-blank title line and bounded Markdown body sent on stdin.

#### Scenario: Same-uid peer is an accepted limitation
- **WHEN** the agent connects to the session bridge under `--userns=keep-id`
- **THEN** `SO_PEERCRED` reports the human uid and is not used to distinguish the sandboxed agent from human processes; the bridge still validates verbs, the recorded allowlist, the recorded remote, and PR provenance, and the socket is exposed only to the intended session.

#### Scenario: Unmount revokes capability immediately
- **WHEN** the session is closed with `skybox unmount`, deleted, or its exported-project record is removed while a bridge is running
- **THEN** subsequent capability calls for that session are refused or impossible because the container/bridge is stopped and the bridge re-reads the recorded allowlist on every call.

## ADDED Requirements

### Requirement: PR updates by provenance and explicit human grants

The system SHALL record the commits the bridge pushes for bridge-created branches and the PRs it opens in human-owned host-only state under `$XDG_STATE_HOME/skybox/{push,pr,allow}` (directories `0700`, files `0600`), separate from per-session state and never mounted into the container. `open_pr` SHALL fast-forward an existing branch only when its remote head is the recorded pushed commit or the head of an open PR granted with `skybox allow-pr`; a granted branch MUST NOT become bridge-owned, so revocation removes push authority on the next call. The system SHALL provide `skybox allow-pr <number> [project]`, `skybox allow-pr --list`, and `skybox allow-pr --remove <number> [project]`, resolving the project through session records and recorded origins.

#### Scenario: Bridge-owned branch is fast-forwarded
- **WHEN** the bridge creates a branch and PR, is called again after a new local commit with `open_pr` for the same branch and base, and the remote head is still the commit the bridge last pushed
- **THEN** the bridge pushes the new commit non-forced and returns the same PR URL, and a subsequent call after the remote branch moved elsewhere is refused without pushing.

#### Scenario: Granted PR permits update and metadata edit
- **WHEN** the human runs `skybox allow-pr <number> [project]` for an open same-repository PR whose head branch lacks an agent prefix, and the agent then calls `open_pr` for a descendant commit on that head branch or `edit_pr` for its title/body/base
- **THEN** the bridge fast-forwards and/or edits that PR non-forced without recording the branch as bridge-owned; a closed PR, a fork PR, the default branch, and a base missing on the recorded remote or equal to the head are refused.

#### Scenario: Grant revocation takes effect
- **WHEN** the human runs `skybox allow-pr --remove <number> [project]` after a granted branch was updated
- **THEN** the next `open_pr` update push and `edit_pr` call for that PR are refused until the human grants it again.

#### Scenario: Grants are repository-scoped and listable
- **WHEN** the human grants PR `#N` in `owner/repo` and invokes `allow-pr --list` or a capability for a different repository
- **THEN** `--list` shows `owner/repo#N` (optionally filtered by project), and the grant does not authorize a PR with the same number in another repository.

#### Scenario: Default branch comes from the recorded remote
- **WHEN** the export's local `origin/HEAD` is modified to point at another branch and the agent calls `open_pr` or is granted a PR whose head is the real remote default branch
- **THEN** the bridge reads the default branch from the recorded remote via `ls-remote --symref` and still refuses pushing to that branch.

#### Scenario: Provenance state unavailable fails safe
- **WHEN** the provenance state directory is missing, unreadable, or corrupt/unavailable to the bridge
- **THEN** `open_pr` may still create a brand-new branch and issue verbs still work, but updating an existing branch and `edit_pr` are refused/disabled, and no provenance or grant is inferred from `.git` or an agent-writable path.

#### Scenario: Allow-pr target resolution and errors
- **WHEN** the human runs `skybox allow-pr` with no project outside a known session, or with an unknown/ambiguous project or malformed number
- **THEN** the command exits non-zero with a diagnostic and changes no grant; with no project inside a session's project it uses that session's recorded repository and origin snapshot.
