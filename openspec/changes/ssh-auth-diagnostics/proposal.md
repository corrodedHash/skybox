# Proposal

## Why

When the recorded GitHub SSH remote cannot be read or pushed because the human's
SSH key is missing from the host ssh-agent, the bridge reports messages like
`could not read the remote: and the repository exists.`. The bridge formats
remote failures with `Output::detail()`, which returns only the last non-empty
stderr line; Git's SSH boilerplate ends with that line and discards the useful
`Permission denied (publickey)` diagnostic. Agents and humans get no hint that
the host ssh-agent needs the key, making a recurring failure look like a broken
repository or missing authentication.

## What Changes

- Add a Git-aware failure summary for remote operations in `skybox-egress`
  that ignores Git's trailing generic access boilerplate and selects the
  meaningful diagnostic line (`fatal:`, `error:`, `ssh:`, or the SSH
  `Permission denied (publickey)` line).
- Classify SSH authentication failures (rejected public key, unavailable or
  refusing agent, signing failure, too many authentication failures) without
  running extra commands or reading host key material.
- Have `skybox-bridge` use the summary for all recorded-remote `git ls-remote`
  probes and `git push`; an SSH authentication failure becomes a refusal that
  includes the underlying diagnostic and tells the human to load the key into
  the host ssh-agent (for example with `ssh-add`) and retry. Other remote
  failures keep their existing context prefix with the meaningful Git error
  line.
- Add egress unit tests and bridge fake-tool tests for SSH probe failures,
  push failures, and non-authentication remote failures.
- Update the README capability requirements/lifecycle notes to state that the
  bridge uses the host ssh-agent and that a failed SSH authentication must be
  fixed on the host before retrying.

## Supersedes / narrows

None. The bridge remains host-side with the fixed validated verbs, argv-only
execution, recorded allowlist and remote validation, and non-force push rules
(D12/D21/D22/D24). D14's egress split is unchanged: `skybox-egress` remains the
only crate that runs remote `git`/`gh`, and `skybox-bridge` remains its only
dependent. Out of scope: forwarding the host ssh-agent into the session
container, copying or reading host SSH keys, automatically running `ssh-add` or
starting an agent, retrying failed pushes, changing `gh` error formatting, and
changing bridge verbs, push authorization, or command argv/environment.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `skybox`: capability verbs report meaningful Git remote failure diagnostics
  and turn SSH authentication failures into actionable host-ssh-agent refusals.

## Impact

- **Code:** `crates/skybox-egress/src/lib.rs`; `crates/skybox-bridge/src/pr.rs`
  and bridge fake-tool tests in `crates/skybox-bridge/src/main.rs`.
- **Docs/specs:** `README.md` and this change's `skybox` delta spec/design.
- **Out of scope:** container mounts, images, packaging, release metadata, and
  `skybox-cli`/`skybox-mcp` behavior. No product version or `pkgrel` change.
