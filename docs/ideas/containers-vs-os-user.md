# Containers (Docker/Podman) instead of a dedicated OS user?

**Status:** idea, undecided. Nothing here is implemented; no file outside this
note changed because of it.
**Captured:** 2026-10-23, against `pkgver 1.1.0` (`pkgrel 2`).
**Related:** `README.md` ("Security model", "Known limitations"), `AGENTS.md`
("Sandbox design decisions"), `todo.md` ("Open decisions"),
[vm-boundary.md](vm-boundary.md) (a KVM guest is the stronger option for the
Docker/opaque-code case this note refuses to weaken the uid for).

---

## The question

Three questions got bundled together. Keeping them apart is most of the work,
because they have different answers and different cheapest fixes:

1. **Could the agent run in a container image instead of under a second OS
   account?** — Yes, technically. But see §1: it is not "instead of a user".
2. **Would that be better?** — It buys real things here and costs real things
   here; see §3–§4. The headline trade is *deleting the most arcane code in the
   repo* against *weakening the containment boundary*.
3. **Would podman mean no sudo at all?** — For the per-project operation, yes.
   Not quite "at all": see §1.

---

## 1. "Instead of a user" is the wrong frame

A rootless container is a **user namespace anchored to your account**, not a
replacement for having an identity. Two consequences:

- **`--userns=keep-id`** maps container uid 1000 to *your* host uid 1000. Your
  files appear writable and files the agent creates are stored as you — exactly
  the two properties the idmapped mount gives today, for free. But the agent
  process is **you** on the host: `id`, `/proc/self`, signals, everything outside
  the mount namespace is confined by the *namespace*, not by uid.
- **Rootless default (no keep-id)** maps container root → your uid. Do **not**
  run the agent as root inside; root inside then equals you outside.
- The truly faithful port is §5-C: explicit `--uidmap` onto a **subuid**, so the
  agent is a distinct uid on the host again, plus an idmapped bind mount so the
  export still looks writable inside.

**Sudo, precisely:** rootless `podman run` / bind mounts / publishing
`127.0.0.1:4096` need no sudo. What may still need root once:

- `/etc/subuid` + `/etc/subgid` entries (`shadow` normally allocates a range
  when the human account is created);
- `newuidmap`/`newgidmap` are setuid binaries — you never call them, but they
  must be installed (`shadow`);
- `loginctl enable-linger $USER`, if the container must survive logout/start at
  boot (otherwise a `systemctl --user` quadlet stops with your session).

**Docker specifically:** the `docker` group is root-equivalent by design — any
member can `-v /:/host` and become root. Rootless Docker
(`dockerd-rootless-setuptool.sh`) exists but is the fiddlier path on Arch
(cgroup v2 delegation, subuid, a user daemon). If this direction is taken,
podman is the right tool; "docker" here should read "podman".

---

## 2. What we would be replacing (the baseline)

Not "a sandbox" in general — this specific machine, with its costs:

| Thing | Where it lives now | Cost today |
|---|---|---|
| Containment | `User=opencode-agent` (`opencode-agent.service:7`) + idmapped bind mount | one `sudo` per project (`skybox:153-176`) |
| Export semantics | `mount -o bind,nosuid,nodev,X-mount.idmap=…` (`skybox:166-175`) | idmap direction is subtle: gid must be the *effective* `Group=` (`skybox:155-167`) |
| Export bookkeeping | `mounted_from`/`agent_target` device:inode compare, basename collision → `-<sha256[:8]>` (`skybox:57-84`) | ~30 lines |
| Teardown | `--unmount` + `/proc/*/{cwd,root,fd}` busy-holder scan + lazy-umount stale-idmap warning (`skybox:86-148`) | ~60 lines, the most arcane in the tree |
| Mount root | `/var/lib/opencode-agent/coding`, `0750`, tmpfiles `D` boot flush (`opencode-skybox.tmpfiles:14-19`) | whole `AGENTS.md` "coding root is disk-backed" decision |
| Shared surface | group `agent-workspace` (sidecar readability + traversal) (`.install:81-105`) | a group with two jobs |
| Client/server handshake | `write-sidecar` → `/run/opencode-agent/server.json` (`write-sidecar:22-27`) | sidecar contract + rotation procedure |
| Toolchain | whatever the host has, or whatever the agent installs into the export | host pollution, non-reproducible |

`skybox` is 188 lines; roughly half of it is export bookkeeping that a
container makes unnecessary.

---

## 3. What containers would buy

1. **No sudo per project.** The main irritant goes away entirely; the mount
   happens inside podman's user namespace.
2. **The mount bookkeeping disappears.** Fixed `/workspace` inside the
   container: no basename collisions, no hashed targets, no inode/`st_dev`
   comparison, no `mountpoint -q` reuse check, no `--unmount`. Deletion, not
   refactoring — `skybox` shrinks to container lifecycle + health check + exec.
3. **The coding root disappears.** `coding/`, its `0750` mode, the tmpfiles `D`
   rule, and the whole "disk-backed vs tmpfs `/run`" argument retire with it:
   the mount namespace dies with the container.
4. **The sidecar and the shared group go.** Port publishing is declared in the
   quadlet; the agent never needs to write a file a human reads.
5. **Reproducible toolchain.** `rust`, `node`, `hk`, `gdb` pinned by the image;
   the host stays clean. Per-project images become possible (a Rust image, a
   Node image) — the thing the current design cannot do at all.
6. **A real filesystem boundary for the agent's own state.** The agent home is a
   volume owned by the container user; the human cannot read the agent's
   credentials by accident (today they are `0700` under a `0750` package dir —
   fine, but one `sudo` from readable).
7. **Per-user stacks.** On a multi-user box each human gets their own agent,
   credentials and containers instead of joining one shared server via a group.

---

## 4. What they would cost

1. **Boundary quality (the big one).** Today: uid **and** mount namespace, and a
   failure fails *safe* (`opencode-agent` cannot touch `~/.ssh` regardless of
   what you mount). With `keep-id`: the namespace **only**, and a failure fails
   *open* — `-v $HOME`, a forwarded ssh-agent socket, `--privileged`, and
   containment is gone with nothing underneath saying no. `AGENTS.md`'s stated
   threat model is a "confused or malicious" agent; the uid is the half that
   survives a bad command line.
2. **"One server, many mounts" breaks.** Podman cannot add a volume to a running
   container (`podman container update` adjusts resources, not mounts). Today N
   terminals share one server and each `skybox` adds a mount. The container
   version needs either
   - one container per project → N `opencode serve` processes (memory), N
     provider credential sets or one shared volume, N ports; or
   - one container, recreated on project switch → sessions die, restart latency,
     and the server's in-memory state is lost.
3. **Image ownership becomes ours.** The PKGBUILD is its own upstream and cannot
   build or pull an image at install time (network, `arch=('any')`). So: a
   `Containerfile` in `packaging/`, built on first run or by a `.install` step,
   plus base-image and `opencode` upgrades — a new maintenance surface, and
   client/server version skew (host TUI vs image server) to think about.
4. **Toolchain must be baked in.** Fine for Rust/Node/mise; not fine the day the
   agent needs a system package, and "install it at runtime" writes subuid-owned
   files into your bind mount (see 5).
5. **uid drift / `nobody` files.** Anything the container creates as root
   (runtime `pacman -S`, `cargo install --root /usr`) lands owned by your
   **subuid** on the host — visible as an unmapped id in your worktree, and
   confusing to fix. Everything must be installed at build time, or committed
   into a volume, never into a bind mount.
6. **Hardening finds a new home.** `SystemCallFilter=@system-service`
   (`opencode-agent.service:59`) does not transfer: containers have their own
   seccomp profile. `gdb` needs `--cap-add=SYS_PTRACE` *and* a relaxed seccomp
   profile; the `hk`/V8/JIT lessons recorded in `AGENTS.md` are about
   `MemoryDenyWriteExecute`, which containers do not set, so that part is moot —
   but the *reasoning* would have to be redone for the new profile, and
   "unconfined seccomp" is a common, silent regression.
7. **Lifecycle.** `systemd --user` + quadlet + linger replaces one system unit:
   more moving parts, stops at logout without linger, and `podman` becomes a
   dependency (plus `podman-docker`, `fuse-overlayfs` maybe).
8. **Perf, minor.** The bind-mounted project dir is native, so builds are fine.
   The container root may go through `fuse-overlayfs` on btrfs, and egress goes
   through pasta/slirp4netns instead of the host stack.
9. **Podman inside the current unit is blocked.** `RestrictNamespaces=true`
   (`opencode-agent.service:45`) forbids the user namespace a rootless podman
   would need — so this is a replacement, not an addition, unless that line goes.

---

## 5. Options

### A. Stay on the OS user; remove the sudo prompt

Keep uid + idmap + all documentation. Remove only the irritation:

- **A1:** a `sudoers.d` fragment with `NOPASSWD` for exactly the two commands
  (`/usr/bin/mkdir -p <coding root>/*` and `/usr/bin/mount -o bind,nosuid,nodev,X-mount.idmap=*`),
  pinned by path and argument prefix. ~5 lines. Still `sudo`, still auditable,
  still a (smaller) privilege grant.
- **A2:** a tiny root helper (socket-activated systemd unit) that performs
  "export this directory" after checking the caller's uid; `skybox` talks to it
  over a unix socket. No NOPASSWD at all, no sudo, and the allowed operations
  are enforced in code rather than in a command line. More work (~a day), more
  code to own, but the boundary stays a uid boundary.

**Verdict:** cheapest possible fix. Recommended *if sudo is the only real
motivation*.

### B. Rootless podman + `--userns=keep-id` (containers, you are the uid)

Sketch — a quadlet at `~/.config/containers/systemd/opencode-agent.container`
(declarative; starts with your session, or at boot once
`loginctl enable-linger $env.USER` has been run):

```ini
[Container]
Image=localhost/opencode-agent:1
ContainerName=opencode-agent
User=1000
Userns=keep-id
PublishPort=127.0.0.1:4096:4096
Volume=%h/.local/share/opencode-agent:/home/agent:Z
Volume=/path/to/project:/workspace
Environment=OPENCODE_SERVER_PASSWORD=...   # or an env-file
Exec=opencode serve --hostname 0.0.0.0 --port 4096
```

`skybox` then: pick/create container for `$PWD` (label or name), wait for
`/api/info` to answer 200 on the published port, exec the **host** client at
`/workspace`. The TUI never enters the container — only the server does, so the
client side is unchanged from today.

**Verdict:** simplest container variant; keeps the current UX; accepts that the
agent is you outside the namespace (§4.1).

### C. Rootless podman + explicit `--uidmap` + `:idmap` (containers, uid boundary kept)

Run the agent as container uid 1000 mapped onto a **subuid**, and mount the
export with `--mount type=bind,src=…,dst=/workspace,idmap` so your files appear
owned by that uid inside (and files it creates reverse-map to you). Requires
kernel ≥ 5.12 and podman ≥ 4.3 (verify with `podman --version` on the target
box), and `podman unshare`-level debugging when the mapping is wrong — the same
class of failure that cost a day under `EOVERFLOW` in `todo.md`.

**Verdict:** the only variant that is honestly "not the current user, but a
container". Most faithful, most fiddly. Worth a prototype *before* committing,
because if the idmap + `--uidmap` combination is painful, B is the fallback and
A remains the status quo.

---

## 6. Comparison

| | A (status quo, no prompt) | B (keep-id) | C (uidmap + idmap) |
|---|---|---|---|
| sudo per project | no (A1/A2) | no | no |
| Agent's host identity | `opencode-agent` (uid) | **you** | subuid (uid) |
| Fails safe on a bad mount arg | yes | **no** | mostly |
| Bad-command blast radius | exported dir | exported dir + your uid elsewhere | exported dir |
| Reproducible toolchain | no | yes | yes |
| Per-project images | no | yes | yes |
| N projects at once | 1 server, N mounts | 1 server per project | 1 server per project |
| Code deleted | 0 | `coding/`, tmpfiles, sidecar, group, ~90 lines of `skybox` | same |
| Code added | ~5 lines / ~200 lines helper | Containerfile, quadlet, image build/update | + mapping logic |
| Debuggability | kernel mount, well documented | podman standard | podman + idmap + uidmap |
| Matches `AGENTS.md` "boundary is the OS user" | yes | **no** (needs a rewrite) | yes, in spirit |

---

## 7. Open questions (defaults recommended)

- [ ] **Which motivation is real?** sudo prompt / host cleanliness /
      reproducible toolchain / per-project images / per-user stacks. *Default:
      prototype A1 first (an hour), then decide whether B's wins justify a
      `pkgver 2.0.0`.*
- [ ] **Is the uid boundary load-bearing, or aspirational?** If the agent is
      already trusted with the whole worktree and its credentials, `keep-id` (B)
      is defensible. If "the agent must not be able to become me" is a promise
      we keep, C or A. *Default: treat it as load-bearing — it is the first line
      of `README.md`.*
- [ ] **One server per project, or one server with N mounts?** B/C force one per
      project. *Default: accept one per project, but measure `opencode serve`
      RSS before committing; if it is ~200 MB, N=5 on a laptop is fine.*
- [ ] **Where does the image come from?** Built locally from a shipped
      `Containerfile` (works offline after first build, but needs a base image
      pull), or published to a registry (needs a registry and a release job).
      *Default: shipped `Containerfile`, built by `skybox --build`/`.install`,
      no registry.*
- [ ] **Agent home/credentials.** Volume under `~/.local/share/opencode-agent`
      vs. kept at `/var/lib/opencode-agent`. *Default: per-user volume, since
      rootless podman is per-user anyway.*
- [ ] **Password source.** `EnvironmentFile` in the quadlet vs. today's
      root-owned `/etc/opencode-agent/password` + sidecar. *Default: env-file
      `0600` in the user's config dir; the sidecar contract retires.*
- [ ] **Boot persistence.** linger + user quadlet, vs. staying login-scoped.
      *Default: linger, so behaviour matches today ("server is just there").*
- [ ] **gdb / ptrace.** Add `--cap-add=SYS_PTRACE` + relaxed seccomp, or leave
      debugging to the host. *Default: leave it; nobody has needed in-container
      gdb yet (`AGENTS.md` "Open: gdb still needs `ptrace`").*
- [ ] **Migration.** Does any of this need to be a migration path from
      `/var/lib/opencode-agent`, or is "uninstall the package, start over" fine
      for a single-user box? *Default: no migration; document it.*

---

## 8. Cheap experiments that would settle the above

Run these *before* writing any `skybox`/`Containerfile` code; each is minutes,
and each answers a question that would otherwise be answered by guessing.

1. **Does `keep-id` give the export semantics we need?** Mount a scratch dir,
   create a file in the container, `stat` it on the host. Expect: your uid.
2. **Does `:idmap` work on this btrfs?** Same test with an explicit `--uidmap`
   onto a subuid; expect the host file still yours and the inside file owned by
   the mapped uid. If it fails, C is dead on this box and B/A remain.
3. **Can a volume be added to a running container?** Confirm the answer is no
   (`podman container update --help`) — this decides the "N containers vs
   recreate" question in §7.
4. **What does `opencode serve` actually cost?** RSS of the current process;
   multiply by the number of projects you realistically have open.
5. **Does the container need `RestrictNamespaces`-level privileges we refuse to
   grant?** Check the quadlet starts with `--cap-drop=all` and the default
   seccomp profile, and that Node/WASM/hk still work inside (the `AGENTS.md`
   surprises were all tooling, not the server).
6. **Is the host TUI compatible with an older/newer image server?** Pin the
   image's `opencode` to the host's version and see whether skew matters.

---

## 9. What each path touches (file level, rough)

**A1** — `packaging/opencode-skybox.sudoers` (new), `PKGBUILD` (install it),
`README.md` ("Requirements: sudo" → "no prompt"), `skybox` (unchanged apart from
a comment). `pkgver` bump (behaviour), or `pkgrel` if you consider it packaging.

**A2** — the above plus `packaging/export-helper` (new, root), a `.service` for
it, `skybox` rewritten to talk to the socket. ~`pkgver 1.2.0`.

**B / C** — `skybox` rewritten (container lifecycle instead of mounts);
`write-sidecar`, `opencode-skybox.tmpfiles` deleted; `opencode-agent.service`
deleted or reduced to a template; `.install` loses the account/group/password
scaffolding and gains image build; `Containerfile` + quadlet added; `PKGBUILD`
`depends=('opencode' 'curl' 'jq' 'podman')`; `README.md` largely rewritten;
`AGENTS.md` loses "Decision: coding root is disk-backed…" and needs its
"Principle: the boundary is the OS user" paragraph re-scoped (C keeps that
principle, B contradicts it). ~`pkgver 2.0.0`.

---

## 10. Recommendation as captured

> **Sequencing:** if the motivation is Docker or running code you do not trust,
> read [vm-boundary.md](vm-boundary.md) first. A KVM guest dominates B and C for
> that case, and it needs neither `--uidmap` nor `:idmap`; A1 then only remains
> interesting for the live-worktree path this note's B/C would replace.

1. Prototype **A1** first — it may dissolve the whole question.
2. If it does not, prototype **C** (keep the uid boundary, gain the image), with
   **B** as the fallback if `--uidmap` + `:idmap` misbehaves.
3. Only go **B** if you decide the uid boundary is aspirational. That is a
   deliberate downgrade of the first sentence of `README.md`, and should be
   recorded in `AGENTS.md` as such, not discovered later.

**Kill criteria:** if experiments 1–3 show the idmap/`--uidmap` path works and
the server's RSS is modest, C is strictly better than the status quo except for
debuggability — then it is a scheduling question, not a design question. If
experiment 2 fails on this filesystem, the container direction still works but
only as B, i.e. as a *weaker* boundary than today.
