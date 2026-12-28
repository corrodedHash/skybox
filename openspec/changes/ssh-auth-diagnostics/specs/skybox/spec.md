# Spec Delta

## ADDED Requirements

### Requirement: Actionable SSH authentication failures

The bridge SHALL turn recorded-remote SSH authentication failures during
capability verbs into a refusal that includes the underlying SSH diagnostic and
tells the human to load the key into the host ssh-agent (for example with
`ssh-add`) and retry. The bridge SHALL NOT retry or read, copy, or forward host
key material.

#### Scenario: SSH key missing from the host agent

- **WHEN** `open_pr` or `edit_pr` probes the recorded remote or `open_pr` pushes,
  and Git fails because SSH authentication is rejected (for example
  `Permission denied (publickey)` or no usable host ssh-agent key)
- **THEN** the bridge refuses without pushing and returns a refusal containing
  the SSH diagnostic line and a host-side `ssh-add`/ssh-agent hint instead of
  only `and the repository exists.`.

### Requirement: Meaningful Git remote failure details

The bridge SHALL report the meaningful Git diagnostic line for recorded-remote
probes and pushes instead of only Git's trailing `Please make sure ... and the
repository exists.` boilerplate.

#### Scenario: Non-authentication remote failure keeps its diagnostic

- **WHEN** a recorded remote `git ls-remote` probe or `git push` fails for a
  reason other than SSH authentication (for example a DNS/connection error or a
  rejected push)
- **THEN** the bridge's refusal includes the meaningful Git error line (such as
  a `fatal:`, `error:`, or `ssh:` line) and not just Git's trailing generic
  access instructions.
