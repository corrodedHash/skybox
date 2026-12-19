# Proposal

## Why

The sandboxed agent cannot currently see the pull request it is working on
through `gh`. This open change captures the question, options, and decision
points from the retired `docs/ideas/github-pr-access.md` ideation note.

## What Changes

- No behavior is decided or implemented yet.
- Record the constraint that "not more" is enforced by credential scope, not
  by a `gh` wrapper or policy.
- Capture four candidate approaches by blast radius (fine-grained PAT, GitHub
  App token broker, filtering proxy, and a static snapshot) and the open
  questions needed before choosing.

## Capabilities

None yet — this is an undecided idea recorded as an active change
(`skip_specs: true`); the capability spec is written once an option is chosen.

## Impact

- Replaces `docs/ideas/github-pr-access.md`; git history preserves the original
  wording.
