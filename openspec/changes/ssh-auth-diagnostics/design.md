# Design

## Context

`skybox-bridge` runs on the host as the invoking user and performs every
recorded-remote Git operation through `skybox-egress` with pinned options,
including `core.sshCommand=ssh` and a scrubbed environment. It inherits the
host's `SSH_AUTH_SOCK` but never mounts host keys or forwards an agent into the
session container. If the host ssh-agent lacks a usable key, OpenSSH prints
something like:

```text
git@github.com: Permission denied (publickey).
fatal: Could not read from remote repository.

Please make sure you have the correct access rights
and the repository exists.
```

`crates/skybox-bridge/src/pr.rs` formats remote probe and push failures with
`Output::detail()`. That method returns the last non-empty stderr line (by
design for `gh` messages), which is `and the repository exists.` for this
failure. The actual SSH diagnostic and the host-side remediation hint are lost.
The same `could not read the remote:` path is used by `open_pr`'s branch probe,
explicit/base validation, `remote_default_branch`, and `edit_pr`'s base check;
`push` uses `git push failed:`.

## Goals / Non-Goals

**Goals:**

- Preserve the meaningful line from Git's multi-line remote failure output,
  especially SSH authentication diagnostics.
- Recognize common SSH authentication failure modes and return an actionable
  refusal that points the human at the host ssh-agent (`ssh-add`) before
  retrying.
- Keep the existing non-SSH error prefixes (`could not read the remote:`,
  `git push failed:`) and existing `gh` formats intact.
- Keep all network execution in `skybox-egress` and the bridge parameterized by
  fixed argv only; no extra probes, key reads, prompts, or retries.

**Non-Goals:**

- Forwarding `SSH_AUTH_SOCK` or host `~/.ssh` into the session container.
- Running `ssh-add`, choosing keys, starting an agent, or prompting the human.
- Changing which commands run, their argv/environment, push authorization, or
  `gh` failure messages.
- Turning connection/authentication failures into retries or silent failures.

## Decisions

### 1. Add a Git-aware remote failure summary to `Output`

Add `Output::remote_detail()` and `Output::is_ssh_auth_failure()` in
`skybox-egress`. `remote_detail()` uses stderr when non-empty (otherwise
stdout), trims non-empty lines, drops Git's generic access boilerplate
(`Please make sure you have the correct access rights` and
`and the repository exists.`), and prefers a diagnostic line: an SSH
authentication line first, then the first `fatal:`, `error:`, `remote:`,
`ssh:`, or `git@` line, otherwise the first remaining line. If filtering leaves
nothing, it falls back to `detail()` so an exit code is still reported.

`is_ssh_auth_failure()` matches stderr/stdout case-insensitively for
`permission denied (publickey`, `could not open a connection to your
authentication agent`, `agent refused operation`, `sign_and_send_pubkey`,
`the agent has no identities`, and `too many authentication failures`.

Keep `Output::detail()` unchanged for existing `gh` callers. Keeping the
Git-specific selection beside the egress capture means the bridge does not need
to parse tool output itself or run any additional commands.

**Alternatives considered:** changing `Output::detail()` globally to return the
first line or full stderr (changes existing `gh` refusal formatting and tests
unnecessarily); showing all of stderr in every refusal (noisy, violates the
one-line `detail()` contract, and still buries the diagnostic); detecting only
the generic `Could not read from remote repository` text (also matches DNS,
connection, and host-key failures, so the hint would be wrong). **Reopen if**
other Git commands need a structured diagnostic, or if OpenSSH message formats
change enough that the marker list misses common failures; the markers are
centralized in `skybox-egress`.

### 2. Format SSH authentication failures as host-side refusals

Add one bridge helper in `crates/skybox-bridge/src/pr.rs`:

```text
if output.is_ssh_auth_failure():
  "SSH authentication to github.com failed: <remote_detail>; ensure your SSH key is loaded in the host ssh-agent (for example, run `ssh-add` on the host) and retry"
else:
  "<existing context>: <remote_detail>"
```

Use it for the `ls_remote_branch_at`, `ls_remote_branch`, and
`ls_remote_default` checks (`could not read the remote`) and for `push`
(`git push failed`). The refusal fails closed with the same authority behavior:
no push is attempted or retried, and the message names the host because the
bridge runs on the host while the agent cannot access the host agent socket.

**Alternatives considered:** probing `ssh-add -l` before every remote call
(racy, rejects file-based or hardware keys that do not use a loaded agent, adds
a new command outside the existing fixed-argv operations); automatically
retrying with host `~/.ssh` paths (the bridge already invokes OpenSSH with the
host environment and must not read or copy key material); surfacing only the
original raw `fatal:` line (hides the actionable `ssh-add` step the agent/human
needs). **Reopen if** the bridge gains a managed credential source or the human
explicitly wants preflight SSH capability checks in `skybox --bridge`.

## Migration

No persisted state, mount list, image, or protocol schema changes. Existing
sessions use the updated error reporting as soon as the new `skybox-bridge`
binary is launched; a running old bridge keeps its old formatting until
restarted (unmount/relaunch).
