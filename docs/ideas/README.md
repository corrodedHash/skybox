# Ideas

Discussion notes for directions that are **not decided and not implemented**.
Each doc says its own status; this index only tracks the question and where it
stands.

| Doc | Question | Status |
|---|---|---|
| [containers-vs-os-user.md](containers-vs-os-user.md) | Run the agent in a container image instead of under a dedicated OS user? | Open — prototype A1 (drop the sudo prompt, keep the uid boundary) pending |
| [vm-boundary.md](vm-boundary.md) | Run the agent in a disposable KVM guest — and does it replace `skybox` or sit beside it? | Open — coexist is leading; prototype M0–M1 (boot time, idle RAM) first |
| [github-pr-access.md](github-pr-access.md) | Let the agent see the PR it is working on via `gh`, and nothing more? | Open — decide between a fine-grained PAT and a GitHub App broker |
