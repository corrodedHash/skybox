# Agent notes

How to work in this repo, and the rules that must not be broken by accident.
The behavior contract is `openspec/specs/`; the user manual is `README.md`;
open changes and unimplemented specs are `openspec/changes/`; historical
rationale (`Dn` records) is in
`openspec/changes/archive/0000-baseline/decisions.md`. New design decisions and
rejected alternatives go in the change's `design.md`.

## OpenSpec workflow

- Before changing behavior, read `openspec/specs/skybox/spec.md` and the
  relevant invariants below.
- Behavior changes go through an OpenSpec change under `openspec/changes/`:
  `proposal.md`, delta `specs/`, `design.md`, and `tasks.md`. The workflow
  skills live in `.agents/skills/`.
- OpenSpec is pinned in `mise.toml`. Validate with
  `mise exec -- openspec validate --all --strict` (or `openspec` directly when
  mise is active). Archive a change only after its tasks are ticked.
- Externally observable behavior belongs in the specs. Structural and security
  invariants stay in code, tests, and this file.

## Before changing the sandbox

Read `openspec/changes/archive/0000-baseline/decisions.md` before touching
`crates/skybox-cli`, the unit, `write-sidecar`, the tmpfiles rule, or the
`.install` hook. D1–D3 are load-bearing, and each exists because the obvious
change broke something real — twice in a way that looked like a bug somewhere
else (file creation failing with `EOVERFLOW`, V8 aborting on a WASM page).

`openspec/changes/containerized-skybox/` is an open, unimplemented change that
would supersede D1/D3; the shipped code and the invariants below still follow
the pre-container design until that change is applied.

## Invariants

One line each; the ID is where the reasoning is (historical `Dn` IDs refer to
`openspec/changes/archive/0000-baseline/decisions.md` unless the active change's
design says otherwise).

- The boundary is the OS user plus the export, **not** the systemd hardening.
  Don't replace it with a namespace or a container without superseding D1.
- `MemoryDenyWriteExecute` stays off. Don't re-add it "for hardening"; it is not
  the boundary and it breaks V8/WASM, `hk` and `gdb`. → D2
- The coding root stays disk-backed at `/var/lib/opencode-agent/coding`,
  flushed by the tmpfiles `D` rule. → D3
- Mount targets live in the root-owned coding root; only `coding/worktrees/` is
  agent-writable. A target the agent can replace with a symlink is not a
  trustworthy allowlist. → D13
- The product version lives in the root `Cargo.toml`; `packaging/PKGBUILD`
  derives `pkgver` from it and owns only `pkgrel`. → D17
- `skybox` maps the service's **effective** gid (`Group=`, read from the
  sidecar), never `opencode-agent`'s passwd primary group. Mapping the wrong gid
  makes every create fail with `EOVERFLOW` while writes keep working. →
  `README.md` "How the export works"
- Each `vm/` guest is a disposable test box, **not** the skybox boundary: no host
  mounts, no host credentials, one key per run, and `skybox vm up`/`down` stay
  human-run (the sandbox has no `/dev/kvm`). Runs are independent — own key,
  `known_hosts` and `Host vm-<id>` alias; `Host vm` is only the newest. → D8,
  D15, D18
- The libvirt domain keeps a `<video>` device. libvirt launches with
  `-nodefaults`, so without it there is no VGA BIOS and GRUB's
  `gfxpayload=keep` triple-faults the guest right after `Booting`. → D11
- Capability calls go through `skybox-bridge` only: validated verbs
  (`open_pr`, `list_issues`, `get_issue`, `create_issue`), argv-only,
  live-mount allowlist, remote recorded by `skybox`. Never add
  `gh_api`/`git(args)` or a shell to it. → D12, D21
- The MCP surface may expose live exports read-only (`skybox://exports`); never
  turn that into a tool or a write path. → D12, D20
- `skybox` opens the chat and forwards no arguments to OpenCode; `skybox
  opencode …` is the explicit agent-side CLI, run as `opencode-agent`. → D16
- The chat client is a child, not an `exec`: `skybox` stays the foreground
  process-group leader so terminal cwd tracking (Alacritty `Ctrl+Shift+N`) stays
  on the host path while OpenCode chdirs into the export. → D23
- Remote egress lives only in `skybox-egress`, and only `skybox-bridge` may
  depend on it. `skybox` may run local host commands but must not depend on the
  egress crate; `skybox-mcp` and `skybox-policy` stay free of egress and
  `Command`. → D14

## Versioning & releases

The root `Cargo.toml`'s `[workspace.package].version` is the single product
version (D17); `packaging/PKGBUILD` derives `pkgver` from it, and `pkgrel` is
the Arch-only package revision. The rule is Arch's:

- **A behavior change bumps the product version** — new features, fixes, changed
  defaults. Run `mise run release --pkgver X.Y.Z`, which updates `Cargo.toml`
  and `Cargo.lock` and resets `pkgrel` to 1.
- **A packaging-only change bumps `pkgrel`** — dependencies, build/install
  hooks, checksum refresh, or an implementation-only rewrite. Run
  `mise run release`. The Rust workspace is copied in `prepare()` and is not in
  `source=()`; edits to `write-sidecar`, the unit or the tmpfiles still
  invalidate `sha256sums`, and any change to shipped code needs a revision —
  never re-cut an existing `pkgrel` silently.
- **Docs change nothing.** `README.md`, `AGENTS.md`, `openspec/` and `.agents/`
  are not in `source=()`, so a commit touching only them needs no revision at
  all.

Committing and tagging stay manual; the commit message is the release note.

## Where things go

Each path has one job. Adding a second kind of content is what makes docs rot.

| Path | Job | Changes by |
|---|---|---|
| `README.md` | user manual: what it does, how to use it, what it guarantees | rewriting |
| `AGENTS.md` | how to work here: conventions, invariants | adding one-line rules |
| `openspec/config.yaml` | planning context and artifact rules | editing |
| `openspec/specs/` | current behavior contract (requirements and scenarios) | syncing/archiving changes |
| `openspec/changes/<id>/` | proposal, delta specs, design, and tasks for work in flight | editing, then archiving |
| `openspec/changes/archive/` | completed changes and the baseline decision/architecture history | archiving |

Open questions are open changes under `openspec/changes/` (for example
`github-pr-access`) until decided. A decided change archives and its design
keeps the rejected alternatives; git history is the archive for superseded
scratch notes.

## Shell

The maintainer's shell is **nushell**. Commands written into docs or handed over
must be valid `nu`: no `\` line continuations, no `&&`/`||` (use `;` and
`try { } catch { }`), and `$env.NAME` for environment variables.
