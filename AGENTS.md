# Agent notes

How to work in this repo, and the rules that must not be broken by accident.
The *why* is in `docs/decisions.md`; *what ships* is in `README.md`; work in
flight is in `commitments.md`; open questions are in `docs/ideas/`.

## Before changing the sandbox

Read `docs/decisions.md` before touching `crates/skybox-cli`, the unit,
`write-sidecar`, the tmpfiles rule, or the `.install` hook. D1–D3 are
load-bearing, and each exists because the obvious change broke something real —
twice in a way that looked like a bug somewhere else (file creation failing with
`EOVERFLOW`, V8 aborting on a WASM page).

## Invariants

One line each; the ID is where the reasoning is.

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
  (`open_pr`, `edit_pr`, `list_issues`, `get_issue`, `create_issue`), argv-only,
  live-mount allowlist, remote recorded by `skybox`. `open_pr` updates only
  branches whose remote head is the commit the bridge pushed, or the head of a
  PR the human granted with `skybox allow-pr`; a granted branch is updated
  non-force and is not recorded as bridge-owned, so revoking the grant revokes
  the push. `edit_pr` only touches PRs the bridge opened or the human granted.
  Provenance and grants live in `$XDG_STATE_HOME/skybox` (human-owned, `0700`),
  never in `.git` or an agent-writable path. Never add `gh_api`/`git(args)` or a
  shell to it. → D12, D21, D24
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
- **Docs change nothing.** `README.md`, `AGENTS.md`, `commitments.md` and
  `docs/` are not in `source=()`, so a commit touching only them needs no
  revision at all.

Committing and tagging stay manual; the commit message is the release note.

## Where things go

Each file has one direction of change. Adding a second kind of content to one of
them is what makes docs rot.

| File | Job | Changes by |
|---|---|---|
| `README.md` | user manual: what it does, how to use it, what it guarantees | rewriting |
| `AGENTS.md` | how to work here: conventions, invariants (this file) | adding one-line rules |
| `commitments.md` | work in flight, each with an exit condition | deleting lines |
| `docs/decisions.md` | `Dn` records: choice, why, what would change it | appending |
| `docs/architecture.md` | component map: trust zones, crate graph, egress rules | rewriting |
| `docs/ideas/` | open questions | deleting files |

An idea does not graduate *in place*: it becomes a decision (yes **or** no), or
a commitment, and the idea file is deleted — git history is the archive. Rules
are in `docs/ideas/README.md`.

## Shell

The maintainer's shell is **nushell**. Commands written into docs or handed over
must be valid `nu`: no `\` line continuations, no `&&`/`||` (use `;` and
`try { } catch { }`), and `$env.NAME` for environment variables.
