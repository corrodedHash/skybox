# Podman-Containerized Agent Sandboxes — Implementation Spec

**Status:** draft · **Platform:** Arch Linux (rootless Podman, cgroups v2) · **Target agent:** pi (`@earendil-works/pi-coding-agent`) · **Provider:** OpenCode Go subscription

* * *

## 1. Purpose

Run a coding agent CLI (`pi`) so that:

1.  The agent process and everything it spawns can only see **one host directory** (the project workspace), bind-mounted at `/workspace`.
    
2.  The agent has **no access** to the invoking user's home directory, SSH keys, cloud credentials, browser profiles, or other projects.
    
3.  The container is **unprivileged**: root inside the container maps to the invoking user; there is no daemon running as root and no `docker` group.
    
4.  Provider credentials are supplied at run time from the caller's environment and are **never baked into an image layer or stored in a volume**.
    
5.  Configuration (default provider/model) is **reproducible from version-controlled files**, not hand-edited inside a container.
    

### 1.1 Goals

*   One `Containerfile` + one `settings.json` + one launcher script, all in one repo directory.
    
*   Works on a stock Arch Linux install with `pacman -S podman`.
    
*   Same workflow on any distro with Podman >= 5 (SELinux and non-SELinux hosts).
    
*   Zero root-level state changes after initial subuid provisioning.
    

### 1.2 Non-goals

*   **Network egress filtering.** Plain bridge networking allows all outbound traffic. See §8.4.
    
*   **Credential brokering / token substitution.** The API key is visible to the agent's own `bash` tool (see §8.2).
    
*   **Scheduled / unattended runs.** This spec covers interactive TUI use. A Quadlet unit is sketched in Appendix B but is not required.
    
*   Replacing a dedicated VM or microVM boundary for untrusted third-party code.
    

* * *

## 2. Threat model

**Assumed:**

*   The agent executes model-generated shell commands and file edits. Those commands may be influenced by content the agent reads (repository files, dependency READMEs, fetched web pages) — i.e. **prompt injection is in scope**.
    
*   The host machine holds valuable credentials in the invoking user's home directory.
    

**Mitigations this spec provides:**
| Threat | Mitigation |
| --- | --- |
| Agent reads `~/.ssh`, `~/.aws`, browser data | Only the project directory is mounted; nothing else from `$HOME` is visible |
| Agent writes to host paths outside the project | Same |
| Container escape yields root on host | Rootless: container uid 0 -> invoking uid; subordinate ids for everything else |
| Agent modifies its own sandbox config or extensions to gain host execution | Agent config lives in a named volume, never in a host directory that pi reads unsandboxed |
| Secrets leaked into an image artifact | Key passed via `-e VAR` (value from caller env) at run time only |

**Not mitigated (documented in §8):** network exfiltration of anything the container can read, including the API key; kernel-level escape via an unprivileged-userns bug.

* * *

## 3. Host prerequisites (Arch Linux)

### 3.1 Install

```bash
sudo pacman -S podman
```

Pulls in `crun`, `conmon`, `netavark`, `aardvark-dns`, `passt`, `catatonit`, `containers-common`. If pacman prompts for an OCI runtime provider, accept the default (`crun`).
No service needs enabling. There is no daemon, and no group membership to request.

### 3.2 Verify (each check corresponds to a failure mode in §7)

```bash
# 1. Subordinate ID range — required for rootless pulls/runs
grep -h "^$USER:" /etc/subuid /etc/subgid
#    expect:  <user>:100000:65536   (useradd on Arch writes this by default)

# 2. Runtime posture
podman info --format 'backend={{.Host.NetworkBackend}} rootless={{.Host.Security.Rootless}} driver={{.Store.GraphDriverName}} cgroups={{.Host.CgroupsVersion}}'
#    expect:  pasta rootless=true overlay v2
```

If check 1 prints nothing:

```bash
sudo usermod --add-subuids 165536-231071 --add-subgids 165536-231071 "$USER"
podman system migrate          # restarts the user's pause process to pick up the new range
```

> Pick a range that does not overlap any existing entry in `/etc/subuid`. `165536` is a safe default when `100000–165535` is already the first user's range.

### 3.3 Notes specific to Arch

*   **No default search registries.** Every image reference must be fully qualified (`docker.io/library/...`). See §7 row 1.
    
*   **Unprivileged user namespaces must be enabled.** Arch enables them by default; only `linux-hardened` turns them off. Rootless Podman depends on them (this enlarges the kernel attack surface — an accepted trade for not running a root daemon).
    
*   **Podman 6 dropped cgroups v1.** Arch boots with v2 by default; nothing to do.
    
*   **pasta is the default rootless network backend.** Container->host communication works on Podman >= 5.3. Only privileged-port _publishing_ (<1024) is restricted, which this design does not use.
    

* * *

## 4. File layout

Everything lives in one repository directory, e.g. `~/src/pi-sandbox/`:

```
pi-sandbox/
├── Containerfile.pi     # image definition            (§5.1)
├── settings.json        # pi defaults, baked into image (§5.2)
└── pi-podman            # launcher, installed to ~/bin (§5.3)
```

Runtime state lives outside the repo:
| Path | Contents |
| --- | --- |
| `~/.local/share/containers/storage` | Podman image store (rootless default) |
| named volume `pi-agent-home` | `/home/node/.pi/agent` — sessions, auth, keys, extensions |
| your project directory | mounted at `/workspace` |

* * *

## 5. Files

### 5.1 `Containerfile.pi`

```dockerfile
# Fully qualified: Arch configures no unqualified search registries.
FROM docker.io/library/node:24-bookworm-slim

# Tools pi's bash / grep / find / ls tools expect to find in a normal repo.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      bash ca-certificates git ripgrep fd-find jq curl \
 && rm -rf /var/lib/apt/lists/*

# pi itself. Requires Node >= 22.19; this base image ships Node 24.
# --ignore-scripts is the upstream-recommended install form.
RUN npm install -g --ignore-scripts @earendil-works/pi-coding-agent \
 && npm cache clean --force

# Create the workspace + agent dir owned by the image's uid-1000 user, so that
# with --userns=keep-id:uid=1000,gid=1000, files land owned by the caller.
RUN mkdir -p /workspace /home/node/.pi/agent \
 && chown -R node:node /workspace /home/node

USER node
ENV HOME=/home/node

# Defaults baked in so a fresh volume starts configured.
COPY --chown=node:node settings.json /home/node/.pi/agent/settings.json

WORKDIR /workspace
ENTRYPOINT ["pi"]
```

**Rationale for the** `node` **user:** the base image already defines uid/gid 1000 as `node`. Mapping the caller's uid to container uid 1000 (`--userns=keep-id:uid=1000,gid=1000`) makes both bind-mounted and volume files behave as if owned by you, regardless of what your host uid actually is.

### 5.2 `settings.json`

```json
{
  "$schema": "https://pi.dev/schemas/settings.schema.json",
  "defaultProvider": "opencode-go",
  "defaultModel": "glm-5.3"
}
```

*   `opencode-go` is pi's **built-in provider ID** for the OpenCode Go subscription; its API key variable is `OPENCODE_API_KEY`. The same variable also authenticates OpenCode Zen (pay-per-use), which is a different provider ID (`opencode`). Pi's subscription table lists Go as "API key" based — no OAuth or `/login` flow required.
    
*   Model IDs must match the live Go catalog (`curl https://opencode.ai/zen/go/v1/models`, or `pi update --models` to refresh the bundled catalog). `glm-5.3` is a featured model with a 1M-token context window and, at time of writing, the largest monthly Go allowance of the featured set.
    
*   To change model later, edit this file and rebuild, **or** use `/model` inside pi, **or** set `defaultModel` to a different ID. Go carries no model lock-in.
    
*   Optional additional keys are documented at pi.dev/docs; `$schema` enables editor validation.
    

### 5.3 `pi-podman` (launcher)

Install to `~/bin/pi-podman`, `chmod +x`.

```bash
#!/usr/bin/env bash
# Run pi inside a rootless Podman sandbox bound to the current directory.
set -euo pipefail

IMAGE="${PI_SANDBOX_IMAGE:-pi-opencode}"
VOLUME="${PI_SANDBOX_VOLUME:-pi-agent-home}"
# keep-id maps the caller's host uid/gid to container uid/gid 1000 ("node").
KEEPID="${PI_SANDBOX_KEEPID:-1000}"

: "${OPENCODE_API_KEY:?export OPENCODE_API_KEY from opencode.ai before running}"

if [ ! -t 0 ]; then
  echo "pi-podman: refusing to run without an interactive terminal" >&2
  exit 2
fi

# Absolute path is mandatory: Podman treats a relative path as a named volume.
WORKSPACE="$(cd "$PWD" && pwd)"

podman volume exists "$VOLUME" || podman volume create "$VOLUME" >/dev/null

exec podman run --rm -it --init \
  --userns="keep-id:uid=${KEEPID},gid=${KEEPID}" \
  -e OPENCODE_API_KEY \
  -v "${WORKSPACE}:/workspace:Z" \
  -v "${VOLUME}:/home/node/.pi/agent" \
  --cap-drop ALL \
  --security-opt no-new-privileges \
  --pids-limit 512 \
  --tmpfs /tmp:rw,nodev,nosuid \
  -w /workspace \
  "$IMAGE" "$@"
```

**Flag rationale**
| Flag | Why |
| --- | --- |
| `--userns=keep-id:uid=1000,gid=1000` | Without it, container uid 1000 maps to a subuid (e.g. 101000): files written into `$PWD` come out owned by that ID, and writes may fail outright. The `uid=`/`gid=` form works regardless of the caller's host uid. |
| `-v "$WORKSPACE:/workspace:Z"` | Absolute path required. `:Z` is a no-op on non-SELinux hosts and correct on Fedora/RHEL. |
| `-v "$VOLUME:/home/node/.pi/agent"` | Named volume, **never** the host's `~/.pi/agent` (§8.3). |
| `-e OPENCODE_API_KEY` | Value-less form copies the variable from the caller's environment into the container. Never written to an image layer. |
| `--cap-drop ALL` | Belt-and-braces; rootless already drops capabilities. |
| `--security-opt no-new-privileges` | Prevents setuid escalation inside the container. |
| `--pids-limit 512` | Bounds fork bombs from generated code. |
| `--tmpfs /tmp:...` | Ephemeral scratch; nothing in `/tmp` survives the session. |
| `--init` | `catatonit` as PID 1, reaping zombies and forwarding signals. |
| `--rm` | No stopped containers accumulate. |

* * *

## 6. Build and run

```bash
# Once per host
cd ~/src/pi-sandbox

# Build (first time, or whenever Containerfile / settings.json change)
podman build -t pi-opencode -f Containerfile.pi .

# Install launcher
install -Dm755 pi-podman ~/bin/pi-podman

# Per session
export OPENCODE_API_KEY='...'         # add to a shell profile or a secret manager
cd /path/to/project
pi-podman
```

To talk to this directory's pi without a container (host install), nothing changes; the sandbox is opt-in per invocation.

* * *

## 7. Verification

### 7.1 Inside the agent session

| Check | Expected |
| --- | --- |
| `!pwd` | `/workspace` |
| `!ls ~` | `/home/node` (container home), **not** the host home |
| `!cat /etc/hostname` | container hostname, not the host's |
| `/model` | lists `opencode-go/*` models; selection of one succeeds |
| Send a trivial prompt | Model responds; `/session` shows token/cost accounting |
| `!echo hi > probe.txt` then on host: `ls -ln probe.txt` | ok; owned by **your** uid, not `101000` |

### 7.2 Host-side checks

```bash
# Image content is reproducible; no key material inside
podman run --rm pi-opencode printenv | grep -i opencode || echo "OK: no baked key"
podman inspect pi-opencode --format '{{.Config.User}} {{.Config.Entrypoint}}'  # node [pi]

# Volume is not your host agent dir
podman volume inspect pi-agent-home --format '{{.Mountpoint}}'
```

### 7.3 Failure-mode -> fix table

| Symptom | Cause | Fix |
| --- | --- | --- |
| `short-name "node" did not resolve to an alias` | Arch ships no unqualified search registries | Fully qualify: `docker.io/library/node:24-bookworm-slim` |
| `potentially insufficient UIDs or GIDs available in user namespace` | No `/etc/subuid` entry for the user | §3.2 `usermod` + `podman system migrate` |
| Files in `$PWD` owned by `101000`, or `Permission denied` on write | Default rootless id mapping | Add `--userns=keep-id:uid=1000,gid=1000` |
| `-v ./proj:...` mounts nothing / is treated as a volume name | Relative bind path | Use an absolute path (`$PWD` expansion in the launcher) |
| `potentially insufficient UIDs` only after adding a new user | Pause process holds stale mapping | `podman system migrate` |
| pi version never changes after rebuild | Build layer cache | `podman build --pull --no-cache -t pi-opencode -f Containerfile.pi .` |
| `settings.json` edits don't reach the container | Named volume shadowing (see §8.1) | `podman volume rm pi-agent-home` or bind-mount the file |
| `/model` shows no `opencode-go` models | Provider key not visible to the process | `export OPENCODE_API_KEY` **before** launching; confirm with `pi-podman --list-models` |

* * *

## 8. Security properties and limitations

### 8.1 Named-volume shadowing (a correctness footgun, not a security one)

On first run, Podman copies the image's `/home/node/.pi/agent` into the fresh named volume. Subsequent rebuilds that change `settings.json` **do not** propagate to an existing volume.
Two options:

```bash
# a) Reset the volume (loses sessions/keys in the volume)
podman volume rm pi-agent-home

# b) Prefer: mount the file itself read-only so the repo always wins
#    add to the launcher:
#    -v "$HOME/src/pi-sandbox/settings.json:/home/node/.pi/agent/settings.json:ro"
```

Option (b) nests a bind mount over the volume path; this works with Podman.

### 8.2 Secrets are visible to the agent's shell

`OPENCODE_API_KEY` is an ordinary environment variable inside the container. The agent's `bash` tool can `printenv` it, and with unrestricted egress it can be sent anywhere a prompt injection directs.

*   Accepted for trusted repos on a personal machine.
    
*   If this is unacceptable: rotate the key per untrusted session, or move to a proxy-based sandbox (Docker Sandboxes `sbx`, or nono's credential proxy) that substitutes a placeholder inside the guest.
    

### 8.3 Never mount the host's `~/.pi/agent` into this container

pi loads extensions from its agent directory in **every project, without a trust prompt**. A container-writable `extensions/` (or `settings.json`, or `models.json` with a `!command` API key) becomes host-side code execution the next time you run pi on the host. Keep it a volume.

### 8.4 No egress filtering

Default bridge networking allows all outbound traffic from the container. A prompt-injected agent can exfiltrate anything it can read — including workspace contents and the API key.

### 8.5 Shared kernel

This is namespaces + cgroups, not a hypervisor. A kernel LPE in an unprivileged-userns-adjacent codepath is out of scope for the boundary. Rootless at least means such an escape lands as your uid, not root.

### 8.6 What is _not_ protected

*   Any host data reachable from `$PWD` via symlink or absolute path the agent opens (the bind mount is the entire view, so this is limited to what you mounted).
    
*   Anything you mount into the container read-write (`/workspace` is read-write by design).
    

* * *

## 9. Lifecycle, upgrades, future work

### 9.1 Routine operations

| Task | Command |
| --- | --- |
| Update pi | `podman build --pull --no-cache -t pi-opencode -f Containerfile.pi .` |
| Reset agent state (sessions, auth, extensions) | `podman volume rm pi-agent-home` (next run recreates it) |
| Inspect container state without starting | `podman image ls`, `podman ps -a` |
| Prune | `podman system prune -f` |

### 9.2 Hardening roadmap (deferred)

1.  **Egress allowlist** — per-container network with only `opencode.ai` reachable. Rootless approaches: a Podman network with a DNS-stub + reverse proxy container, or host-level `nftables` egress rules for the container's subnet (requires root, so it breaks the rootless-only property).
    
2.  **Credential substitution** — a proxy container that holds the real key and swaps a placeholder header, so the guest never sees it. This is exactly what `sbx`'s proxy does; consider adopting it if the threat model tightens.
    
3.  **Read-only workspace option** — a `--ro` variant of the launcher for review-only sessions.
    
4.  **Multi-project isolation** — currently one named volume serves all projects (shared sessions/skills). If isolation should extend to agent state, switch to per-project volumes: `pi-agent-home-$(basename "$WORKSPACE")`.
    
5.  **MicroVM boundary** — for untrusted code, replace the container with a per-session VM (e.g. Gondolin/libkrun, or `sbx`); the Containerfile and launcher approach stay otherwise unchanged.
    

* * *

## Appendix A — Mapping from the previous Docker setup

| Docker | Podman |
| --- | --- |
| `FROM node:24-bookworm-slim` | `FROM docker.io/library/node:24-bookworm-slim` |
| `docker build -t ... -f Dockerfile.pi .` | `podman build -t ... -f Containerfile.pi .` |
| `docker run ...` | `podman run ... --userns=keep-id:uid=1000,gid=1000` |
| implicit "any uid, root-owned store" | rootless userns; container uid 1000 = caller uid 1000 |
| no daemon/group | **still** no daemon/group (advantage over Docker) |
| `usermod -u` hack for non-1000 host uid | unnecessary — `keep-id:uid=1000,gid=1000` handles it |
| volume semantics | identical (`-v name:/path` copies image contents on first use) |

## Appendix B — Optional: Quadlet unit (not recommended for interactive use)

Quadlet models long-lived services; pi is an interactive TUI started from arbitrary directories. Included only for completeness (e.g. if pi is later driven via `-p` / JSON mode on a schedule).
`~/.config/containers/systemd/pi-sandbox.container`:

```ini
[Container]
Image=localhost/pi-opencode:latest
Environment=OPENCODE_API_KEY
UserNS=keep-id:uid=1000,gid=1000
Volume=pi-agent-home:/home/node/.pi/agent
Volume=/home/USER/src/myproject:/workspace:Z
WorkingDir=/workspace
DropCapability=ALL
NoNewPrivileges=true
PidsLimit=512

[Install]
WantedBy=default.target
```

Replace `/home/USER/src/myproject` with the real path. Then `systemctl --user daemon-reload`. Quadlet needs a real user systemd session (`loginctl enable-linger` helps, and `sudo -iu` will _not_ provide a user session).

* * *

## Appendix C — Quick reference (TL;DR)

```bash
# --- one-time host setup ---
sudo pacman -S podman
grep -h "^$USER:" /etc/subuid /etc/subgid    # if empty: usermod --add-subuids ... && podman system migrate

# --- one-time repo setup ---
mkdir -p ~/src/pi-sandbox && cd ~/src/pi-sandbox
# ...write Containerfile.pi, settings.json, pi-podman (§5)...
podman build -t pi-opencode -f Containerfile.pi .
install -Dm755 pi-podman ~/bin/pi-podman

# --- per session ---
export OPENCODE_API_KEY='...'
cd /path/to/project && pi-podman
```