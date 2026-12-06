# Architecture

What runs as whom, what data each process can see, and where a byte can leave
the machine. This is the component map for the Rust workspace; the *why* is in
`docs/decisions.md` (D1, D12–D14), and the user-facing contract is in
`README.md`.

The short version: the runtime split is the security boundary, and the Cargo
dependency graph is the audit trail. The agent-side binary cannot link the
crate that talks to GitHub.

## Trust zones

| Zone | Runs as | Holds | Boundary? |
|---|---|---|---|
| host | you: `skybox`, `skybox-bridge`, `skybox-vm` | your files, SSH key, `gh` login, network | yes — the OS user is the boundary (D1) |
| sandbox | `opencode-agent`: OpenCode server, `skybox-mcp` | arbitrary code, the exported mounts only | yes — the export is the other half (D1) |
| remote | GitHub, the model provider | — | outside the machine |

The bridge is a *second* OS-user boundary: it runs as you, not as the agent, so
a credential never has to enter the sandbox (D12). Everything below is an
additional review property on top of that, **not** a replacement for it: a bug
in `skybox-bridge` still runs with your authority.

## Runtime map

```text
OpenCode server (opencode-agent)
  │  MCP over stdio, newline-delimited JSON-RPC 2.0
  ▼
skybox-mcp (opencode-agent)                 no credential, no policy
  │  AF_UNIX, newline-delimited JSON-RPC, SO_PEERCRED
  ▼
skybox-bridge (you)                         live-mount allowlist + recorded origin
                                            + human-owned push/PR records and grants
  │  argv only, no shell
  ├──▶ git push  ── SSH ──▶ GitHub          commits + branch name
  ├──▶ gh pr create ─ HTTPS ▶ GitHub        title + body
  ├──▶ gh pr edit ─ HTTPS ▶ GitHub          number + title/body/base
  └──▶ gh issue list/view/create ─ HTTPS ▶ GitHub
                                            number, title, body, state
```

`skybox` (you) is beside this path, not on it:

```text
skybox (you)
  ├── sudo mount/umount          export / unmount the cwd or a named export
  ├── /proc/self/mountinfo       list the live exports (`skybox list`)
  ├── HTTP 127.0.0.1:4096        health check only
  ├── spawn opencode             chat client (child); injects --server + agent-side path
  ├── sudo -u opencode-agent     only with `skybox opencode` (agent-side CLI)
  ├── exec skybox-bridge         only with --bridge
  └── exec skybox-vm             only with `skybox vm` (human-run guest lifecycle)
```

The chat path forwards no OpenCode arguments: `skybox`'s own flags are parsed
and anything else is rejected. `skybox opencode …` is the explicit escape hatch
and runs the CLI as `opencode-agent` in its home, so config/auth/MCP commands
touch the agent's files, not the human's.

### The MCP path

MCP is the protocol between the OpenCode server and a local tool server. The
server starts `skybox-mcp` as a stdio child when the *server* starts — which may
be before any `skybox` session exists. That ordering is why the shim is not a
thin `socat`:

- `skybox-mcp` answers `initialize`, `ping`, `tools/list`, `resources/list`,
  `resources/read` and `prompts/list` itself. It always advertises the
  capability manifest (`open_pr`, `edit_pr`, `list_issues`, `get_issue`, `create_issue`),
  whether or not a bridge is listening. `resources/list` advertises one
  read-only resource, `skybox://exports`; `resources/read` builds its JSON from
  the shim's own mount table (`live_exports`), so an agent can discover the live
  exports without a bridge, a credential or a shell.
- It forwards only `tools/call`, lazily, by enumerating
  `coding/.bridges/<uid>/*.sock` and trying each bridge. A bridge that does not
  own the requested export answers `{"data":{"skybox":"not-exported"}}`, which
  means "try the next one"; anything else is the result.
- `skybox-bridge` starts only when the client asks for it (`skybox --bridge`).
  It listens on a per-session socket (`bridge-<pid>.sock`), accepts only the
  agent uid (`SO_PEERCRED`), and exits when the client that started it does.
  Several sessions may coexist; the agent gets the union of their exports (a
  known limit, D12).
- The bridge re-reads `/proc/self/mountinfo` on every call, so `skybox unmount`
  removes a repository from the allowlist immediately, with no registration
  step. The remote is the snapshot `skybox` wrote to
  `.bridges/<uid>/origins/<mount-name>`, because `.git/config` is inside the
  export and therefore agent-writable. The pushed-commit/PR records and the
  `allow-pr` grants live in `$XDG_STATE_HOME/skybox`, in the human's home; the
  agent cannot read or write them, and they survive the reboot that clears
  `coding/`. An existing branch is updatable only when its remote head is the
  recorded push, or an open PR for that head is in the `allow` records. A
  granted branch is never turned into a push record: the grant is re-read on
  every push, so `skybox allow-pr --remove` revokes the authority.

The wire protocol between shim and bridge is the same JSON-RPC envelope as MCP,
restricted to `ping` and `tools/call`. Keeping it line-delimited means both
sides are testable with a pipe and a string, and the shim can be replaced
without touching the bridge.

## Workspace

```text
crates/
  skybox-types/     ids, limits, the capability manifest; no I/O
  skybox-proto/     JSON-RPC envelopes and line framing; no I/O beyond serde
  skybox-policy/    pure decisions: mountinfo, export resolution, branch,
                    remote and issue-request rules; no process, no socket,
                    no clock
  skybox-egress/    the only crate that names a remote destination or builds
                    git-push / gh command lines (PR and issue verbs)
  skybox-state/     human-owned records: pushed commits, opened PRs, explicit
                    grants; filesystem only, no policy or egress
  skybox-mcp/       bin: agent-side MCP shim (the capability manifest plus
                    read-only `skybox://exports`)
  skybox-bridge/    bin: human-side policy server
  skybox-cli/       bin `skybox`: export, list and unmount exports, grant PRs,
                    start the bridge, dispatch `opencode` and `vm`
```

`vm/` is a separate Cargo project, not a workspace member: bin `skybox-vm`
(installed on x86_64), the human-run libvirt lifecycle. `skybox vm` execs it;
it is not linked into `skybox`. Each run has a record in the human state dir
(`~/.local/state/opencode-vm/vms/<id>.json`), its own key and `Host vm-<id>`
block; one `flock` serializes lifecycle changes, while several libvirt domains
run concurrently (D18).

Dependency direction (an arrow means "may depend on"):

```text
types ──▶ proto ──▶ mcp ──▶ policy
  └────────────────────────▶ policy
policy ──▶ egress
state            (human-owned record files; no policy, egress or process)
bridge ──▶ policy, egress, state
cli ──▶ policy, state
```

`skybox-mcp` may depend on the pure `skybox-policy` crate for the read-only
`skybox://exports` view; it still does not link `skybox-egress` and has no write
path besides forwarding the capability verbs to the bridge.

cli (bin `skybox`) depends on the pure `policy` crate for mount-table parsing;
it has no egress crate and no VM code linked in (it execs `skybox-vm`), and it
only runs local host commands.
```

The load-bearing edges:

| Crate | May depend on `skybox-egress`? | May spawn a process? | May open a network socket? |
|---|---|---|---|
| `skybox-types` | no | no | no |
| `skybox-proto` | no | no | no |
| `skybox-policy` | no | no | no |
| `skybox-state` | no | no | no |
| `skybox-egress` | — | yes, `git`/`gh` only | no (the child does) |
| `skybox-mcp` | **no** | no | AF_UNIX client only |
| `skybox-bridge` | yes | yes, via `skybox-egress` | AF_UNIX listener only |
| `skybox-cli` | no | `sudo`, `mount`, `umount`, `setsid`, `opencode`, exec `skybox-bridge`/`skybox-vm` | TCP to `127.0.0.1` only |

There is deliberately **no multicall binary**. If `skybox mcp` were a subcommand
of one executable, the agent-side process would link the egress code even when
it never calls it, and the graph would stop telling the truth. Separate
binaries keep the property visible in `/usr/bin` and in `cargo tree`.
`skybox vm` is not an exception: it is an `exec` dispatcher to the separate
`skybox-vm` binary, not a linked subcommand.

## Rules

1. **One egress crate.** `skybox-egress` owns every remote destination name,
   the closed set of verbs, the environment allowlist for the child, and the
   argv construction. No other crate may name `github.com`, construct a
   `git push` or `gh` command, or depend on an HTTP/TLS crate.
2. **Only the bridge depends on it.** `skybox-mcp` and `skybox` must build
   without `skybox-egress` in their dependency tree. This is checked, not
   promised (see "Enforcement").
3. **Policy is pure.** `skybox-policy` takes explicit inputs (`MountTable`,
   `GitState`, `RecordedOrigin`, the request) and returns a `Plan` or a
   `Refusal`. No `Command`, no sockets, no `SystemTime`, no `env::var`.
   Filesystem reads needed to resolve an export are passed in or read through a
   small trait, so the decisions can be unit-tested without a sandbox.
4. **One capability manifest.** Every verb is declared once: name, description,
   input schema, egress classes, and the fields that leave the machine. The MCP
   `tools/list` output, the bridge dispatch, the documentation table and the
   egress tests all derive from it. Adding a verb is one deliberate change.
5. **Plan, then execute.** The bridge validates and builds an immutable plan
   per verb (`OpenPrPlan`, `UpdatePrPlan`, `IssueListPlan`, `GetIssuePlan`,
   `CreateIssuePlan`).
   The egress crate turns the plan into argv and runs it. A plan is data, so it
   can be logged and asserted on in tests.
6. **No shell.** Every agent-supplied string is an argv element. There is no
   `sh -c` on either side of the boundary.

## Capability manifest

The manifest is the small, reviewable answer to "what can be sent where":

```rust
pub enum Egress {
    GitPushSsh,   // commits + ref name to the recorded remote
    GithubApi,    // PR/issue metadata to github.com through gh
}

pub enum Field {
    Repo, Branch, Base, Title, Body, IssueNumber, IssueState, Limit, PrNumber,
}

pub struct Capability {
    pub name: &'static str,            // "open_pr", "list_issues", ...
    pub description: &'static str,
    pub egress: &'static [Egress],
    pub outbound: &'static [Field],
    pub schema: fn() -> serde_json::Value,
}

pub static CAPABILITIES: &[&Capability] =
    &[OPEN_PR, EDIT_PR, LIST_ISSUES, GET_ISSUE, CREATE_ISSUE];
```

`skybox-mcp` uses `name`/`description`/`schema` to answer `tools/list`; it never
sees the egress implementation. `skybox-policy` uses `outbound` to bound and
validate the request. `skybox-egress` has one implementation per `Egress`
variant, and a test fails if a declared variant has no implementation.

## What leaves, and from where

| Data | Created by | Stored | Leaves the box via | Destination |
|---|---|---|---|---|
| `repo` (agent-side path) | agent | request memory; audit log | — (local only) | — |
| `branch` | agent | request memory; git ref | `git push` refspec, `gh --head` | recorded remote, `github.com` |
| `base` (optional) | agent | request memory; audit log; push/PR record | `gh pr create --base`, `gh pr edit --base` | `github.com` |
| commits | the export | `.git` in the export | `git push` | recorded remote |
| `title`, `body` | agent | request memory; audit log (`title` only) | `gh pr create` / `gh pr edit` / `gh issue create` | `github.com` |
| PR `number` | agent | request memory; audit log | `gh pr view/edit` argv | `github.com` |
| issue `number`, `state`, `limit` | agent | request memory; audit log | `gh issue list/view/create` argv | `github.com` |
| pushed commit, opened PR | bridge | `$XDG_STATE_HOME/skybox/push`, `/pr` | never | local |
| explicit grant | you (`skybox allow-pr`) | `$XDG_STATE_HOME/skybox/allow` | never | local |
| SSH key, `gh` token | you | your home / keyring | read by `git`/`gh` children only | never read by our code |
| audit record | bridge | `.bridges/<uid>/audit.log` | never | local |

The audit record is JSON per call (`ok`, `tool`, `repo`, the bounded scalar
arguments, `url`, bounded error). It is the human's log of what the bridge did,
not a second policy input.

## Enforcement

These are the checks that keep the table true. They belong in `mise run test`
or CI:

- `cargo tree -p skybox-mcp --edges normal` must contain no `skybox-egress`,
  `skybox-state`, `reqwest`, `hyper`, `rustls`, `openssl`, or `ureq`.
- A source check over `skybox-mcp` and `skybox-policy` rejects `Command::new`,
  `TcpStream`, `UdpSocket`, and `std::net`. `skybox-cli` may run local host
  commands, but a check rejects `skybox-egress`, HTTP/TLS crates, and any
  address other than `127.0.0.1`.
- Unit tests for the policy crate port the Python cases: mountinfo escaping,
  export containment, symlink escape, foreign owner, SSH remote forms, branch
  prefixes, git storage symlinks/alternates, repo-local `url.*` rewrites.
- `skybox-egress` tests run with fake `git` and `gh` binaries on `PATH` that
  record argv and environment; they assert exactly which plan produces which
  child invocation, and that title/body appear only in the expected one.
- Optional acceptance check: run `skybox-mcp` under
  `strace -f -e trace=network` and assert only `AF_UNIX` sockets. Linux-only,
  like the rest of the project.

## Packaging and versions

- `Cargo.lock` is committed, and `vm/Cargo.lock` separately. `prepare()` copies
  both trees from the repository root (makepkg would flatten a local
  `source=()` tree) and runs `cargo fetch` for each; the build is
  `cargo build --release --locked --offline`. `makedepends=('cargo')`; `git`
  stays (the bridge runs it); `github-cli` and `openssh` stay optional.
- The product version is `[workspace.package].version` in the root
  `Cargo.toml` (D17). `packaging/PKGBUILD` derives `pkgver` from that field and
  owns only the Arch-specific `pkgrel`; a Nix flake can read the same field with
  `builtins.fromTOML`. The root binaries inherit the version, so `skybox
  --version` and the MCP `serverInfo.version` report it directly. The separate
  `vm/` crate keeps its own tool version.
- `skybox`, `skybox-mcp` and `skybox-bridge` install to the same three paths as
  the original implementations, so an upgrade does not change the unit or the
  MCP entry. On `x86_64` the package also installs the separate `vm/` crate as
  `/usr/bin/skybox-vm`; `libvirt`, `qemu-base`, `qemu-img`,
  `cloud-image-utils` and `passt` are optdepends. On `aarch64` the crate is not
  built (it is x86_64-only today).
- `write-sidecar` (15 lines) and `scripts/release` stay shell. Porting them
  would add build surface without removing a trust question.

## Migration order

The port is complete: `skybox-mcp`, `skybox-bridge` and `skybox` are the Rust
binaries, and the Python bridge/shim, their tests and the original shell client
have been removed. What remains is the fresh-box acceptance pass in
`commitments.md`; until its boxes are ticked, the package ships only the Rust
binaries.

## Non-goals

- This is not an HTTP GitHub client. `gh` already handles auth, 2FA, SSO and
  enterprise configuration; the bridge only decides *whether* and *what* to
  invoke.
- The crate split is not a security boundary. It reduces the chance that
  remote authority is added to the agent-side process by accident, and it makes
  such a change visible in review and `cargo tree`.
- No async runtime. These programs are small, blocking, and line-oriented; a
  runtime would add a large dependency graph and hide the few I/O points the
  architecture is trying to keep visible.
