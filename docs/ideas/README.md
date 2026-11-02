# Ideas

Questions that are **not decided and not implemented**. An idea is not an
incomplete commitment: it ends when a *decision* is made, and "no" is a normal
outcome — the file is then deleted and the outcome recorded as a `Dn` in
`docs/decisions.md` (or, when nobody disputed it, as a line in
`commitments.md`). Git history is the archive. A decided idea left in place
becomes a third copy of the same conclusion, and the stale one wins by being
easier to find.

Rule of thumb: an idea untouched across two `pkgver` bumps gets decided (yes or
no) or deleted. A row with `—` for a doc is a one-line question that has not
earned a file yet; give it one once it outgrows the cell.

| Doc | Question | Next |
|---|---|---|
| [containers-vs-os-user.md](containers-vs-os-user.md) | Run the agent in a container image instead of under a dedicated OS user? | decide — prototype A1 (drop the sudo prompt, keep the uid boundary) first; it may dissolve the question |
| [vm-boundary.md](vm-boundary.md) | Run the agent in a disposable KVM guest — and does it replace `skybox` or sit beside it? | Open — M0–M1 spike boots a QEMU guest; prior art and VMM choice in §13; next E1 (boot time, idle RAM) |
| [github-pr-access.md](github-pr-access.md) | Let the agent see the PR it is working on via `gh`, and nothing more? | decide — fine-grained PAT (personal repos) vs GitHub App broker (org-owned) |
| — | Do we want in-sandbox `gdb`? It needs `ptrace` added to `SystemCallFilter=@system-service`; today debugging fails with EPERM. | decide — only if someone actually asks for in-sandbox debugging |
