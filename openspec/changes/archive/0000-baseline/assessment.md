# Agent sandbox security assessment

> Archived 2026-12-19 as part of the OpenSpec migration. Point-in-time assessment
> against the pre-migration OS-user design; paths under `docs/` refer to
> pre-migration locations preserved in git history.

**Date:** 2026-12-05
**Assessor:** the sandboxed agent itself (`opencode-agent`, uid 958)
**Scope:** `opencode-agent.service`, the exported mounts under
`/var/lib/opencode-agent/coding`, and the `skybox` capability bridge.
**Method:** read-only probes of the unit, filesystem permissions, `/proc`,
localhost listeners, and the bridge's on-disk artefacts. No authentication
attempts, no access to the host user's home/keyring/mail, no packet capture, and
no writes outside the agent workspace. Point-in-time: re-check after unit or
bridge changes.

This complements `docs/architecture.md` and `docs/decisions.md` (D1, D12). It
does not replace the OS-user/export boundary; it measures what remains *inside*
that boundary.

## Summary

The OS-user and export boundaries hold. From inside the sandbox the agent cannot
read the host user's home, keyring, mail, browser data, or journal; cannot
signal or ptrace host processes; cannot become root; and cannot capture packets.
The residual risk is:

1. **The delegated GitHub capability.** The bridge pushes a branch and opens a
   PR as the host user. CI that runs on that branch or PR can expose repository
   secrets before a human reviews it. This is the highest-impact path.
2. **Unrestricted egress.** The sandbox can reach the internet, the LAN, and
   localhost. Anything readable can leave the machine.
3. **No resource limits.** Memory, CPU, tasks, and disk are effectively
   unbounded.
4. **Reachable localhost services.** Notably the host's mail bridge;
   authentication is required, but the service is exposed to any local uid.
5. **Shared kernel.** `io_uring` and `userfaultfd` remain available; a kernel
   bug is the tail risk.

## Confirmed controls

| Control | Observation |
|---|---|
| Identity | uid 958, gid 1001 `agent-workspace`; no supplementary groups |
| Capabilities | `CapEff`, `CapPrm`, and `CapBnd` are all `0` |
| Privilege escalation | `NoNewPrivileges=1`; seccomp filter (`Seccomp=2`); `RestrictNamespaces=yes`; user-namespace creation denied; unprivileged BPF disabled |
| Filesystem | `ProtectSystem=strict`, `/` read-only; `ReadWritePaths=/var/lib/opencode-agent`; `PrivateTmp=yes`; `PrivateDevices=yes` |
| Host data | the host user's home is `0700`; `/root` is `0750 root:root`; `/etc/shadow` is unreadable; the journal is inaccessible; the Docker socket is `0660 root:docker` |
| Process isolation | cross-uid signals and `/proc/<pid>/environ` are denied; an X11 no-auth handshake was rejected |
| Devices | no `/dev/dri`, `/dev/video*`, or `/dev/input`; Wayland/PipeWire/keyring/ssh-agent sockets are under `/run/user/1000` (`0700`) |
| Network capture | no `AF_PACKET`, raw sockets, or netlink; no `CAP_NET_RAW`; no ARP spoofing or promiscuous mode |
| Credentials | no GitHub token or SSH key in the agent home; the bridge runs as the host user; recorded origins are `0700` |
| System files | no world-readable private keys found in `/etc`; only public CA certificates |

## Residual capabilities

### Read

- The exported checkouts under `/var/lib/opencode-agent/coding`, including full
  `.git` history. Anything ever committed — including deleted secrets — is
  readable.
- The agent's own `opencode.db` (all session content, including anything pasted
  into chat) and shell snapshots/logs.
- `/proc` metadata: process command lines, listening ports, and every TCP
  endpoint in the shared network namespace. No payloads, DNS queries, or SNI.
- World-readable `/etc` configuration and the ARP table.

The host user's home remains unreadable because it is `0700`. Note that this is
the only barrier: the unit sets `ProtectHome=no`.

### Write/modify

- The agent workspace, exported checkouts, and `/dev/shm` (shared `1777`;
  `PrivateTmp` does not cover it).
- Remote branches, PRs, and issues in the shared repositories, as the host user.
- Not host files, system units, or other users' data.

### Network

- Outbound internet, LAN, and localhost are reachable. `IPAddressAllow` and
  `IPAddressDeny` are empty.
- Localhost listeners visible at assessment time: DNS (`53`), the host's mail
  bridge SMTP/IMAP (`1025`, `1143`), an unidentified HTTP/2 service (`33499`),
  KDE Connect (`1716`), and the agent's own OpenCode server (`4096`).
- The mail bridge advertises STARTTLS and AUTH; no password was available, so no
  mail was read. The service is still exposed to any local uid.
- Packet capture, DNS/SNI observation, and ARP spoofing are blocked.

### Resource exhaustion

- `MemoryMax`, `MemoryHigh`, and `CPUQuotaPerSecUSec` are `infinity`;
  `TasksMax=37152`; no disk quota. The filesystem had roughly 580 GB free.
- `/dev/shm` is shared tmpfs; filling it consumes RAM.

### GitHub capability

- The bridge is narrow and well-scoped: live export only, recorded GitHub SSH
  origin, allowed branch prefixes, no default branch, no force-push, no
  overwriting existing branches, and hooks/alternates/`url.*` rewrites disabled.
  Invocation is argv-only, with no shell.
- The MCP tool schema is not the boundary: `skybox-mcp` runs as the agent and the
  bridge socket is group-writable, so the agent can speak the bridge protocol
  directly. The bridge is the enforcement point.
- The bridge pushes with the host user's SSH key and opens PRs/issues with their
  `gh` login. Actions are attributed to the host user.

## Findings

### F1 — High: CI secret exposure through pushed branches and PRs

The bridge pushes a new prefixed branch to the recorded repository and opens a
PR. If a workflow runs on that branch or PR with repository secrets — `on: push`
with a broad branch filter, same-repository `pull_request`,
`pull_request_target`, or issue-triggered automation — the agent can modify the
workflow/code and exfiltrate those secrets before human review. Fork-based PRs
are safer because forks do not receive secrets by default.

Recommendations:

- Use a dedicated bot account/fork for agent contributions, or require approval
  for workflow runs from agent branches.
- Keep `GITHUB_TOKEN` read-only; do not expose repository secrets to
  `pull_request` workflows from agent branches.
- Avoid `pull_request_target`; if it is required, never check out the PR head
  with secrets in scope.
- Protect the default and release branches; require reviews; audit push and
  workflow-run events.
- Treat agent-authored commits, PR bodies, and issues as untrusted input.

### F2 — High: unrestricted egress

The sandbox can reach arbitrary internet and LAN destinations. Any data the
agent can read can leave the machine; the same path enables prompt-injection
exfiltration.

Recommendations:

- Add an egress policy (`IPAddressDeny=any` plus narrowly scoped allows), or
  place the agent in a private network namespace behind a proxy.
- Block LAN destinations and the localhost mail/h2/KDE Connect ports for uid
  958.
- Log outbound connections from the sandbox and alert on new destinations.

### F3 — Medium: no resource limits

A compromised or runaway agent can exhaust memory, CPU, PIDs, or disk, degrading
the host.

Recommendations:

- Set `MemoryMax`, `MemoryHigh`, `CPUQuota`, `TasksMax`, `LimitNOFILE`, and
  `IOWeight`.
- Put `/var/lib/opencode-agent` on a subvolume with a quota; bound `/dev/shm`
  with `PrivateIPC=yes` or a sized `TemporaryFileSystem`.

### F4 — Medium: `ProtectHome=no`

`/home` is visible; the host home is protected only by its `0700` mode. Any ACL,
bind mount, or permission change exposes it.

Recommendation: set `ProtectHome=yes` and keep the host home at `0700`.

### F5 — Medium: localhost services reachable

The mail bridge, the HTTP/2 listener, KDE Connect, and DNS are reachable from the
sandbox. Authentication protects the mail service, but exposure to any local uid
is unnecessary.

Recommendations: firewall localhost ports by `skuid 958`; prefer a private
network namespace with only the OpenCode control channel allowed; identify and
authenticate the HTTP/2 service.

### F6 — Low: seccomp permits high-risk kernel surfaces

`io_uring_*`, `userfaultfd`, and `keyctl`/`add_key`/`request_key` are allowed.
They are useful for exploits and are unlikely to be needed by the agent.

Recommendations: block them if unused; set `SystemCallArchitectures=native`.

### F7 — Low: verify push redirection is impossible

The bridge validates `remote.origin.url` against the recorded origin and refuses
`url.*` rewrites. `remote.origin.pushurl` is a separate Git setting and was not
observed in the bridge's strings. Because the export's `.git/config` is writable
by the agent, confirm the bridge pushes to the explicitly validated URL, not the
`origin` remote name. Add a regression test with a hostile
`pushurl`/`pushInsteadOf` configuration.

### F8 — Informational: session content and exports are data at rest

`opencode.db` contains the full session history, including pasted secrets.
Exported repositories include full git history. Do not paste secrets into chat;
audit exports for committed credentials; rotate anything exposed.

### F9 — Informational: UI integrity

The host chat client attaches to the agent-side OpenCode server. A compromised
agent controls what that UI displays. Keep an external audit trail (journal,
nftables, GitHub audit log) rather than relying on the transcript.

## Out of scope

- The `skybox vm` guest and its SSH keys (`127.0.0.1:4097/4098`) were not
  assessed.
- Host kernel and systemd versions were not audited for known vulnerabilities.
- The host user's `gh` token scope and repository workflow configuration were not
  inspected; F1 depends on them.

## Bottom line

The sandbox does what D1 says it should: it contains the agent to its OS user and
exported mounts. It does not, and is not intended to, contain the consequences of
the capabilities deliberately delegated to the agent. The highest-value hardening
is to treat agent branches/PRs as untrusted for CI, bound egress, and cap
resources. The filesystem boundary itself held under this assessment.
