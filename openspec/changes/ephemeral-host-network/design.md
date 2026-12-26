# Design

## Context

See `proposal.md` for motivation and the delta specs for required behavior.

Today `crates/skybox-cli` builds one rootless Podman container per project
with a deterministic container name, `--userns=keep-id`, explicit bind mounts,
and `--network=pasta:-T,<vm-start>-<vm-end>`. Session state, host state,
shared agent config/auth, and Podman image/container storage are persistent
unless the user deletes them. The network argument is built in
`vm_access::network_arg()` and included in the container configuration
fingerprint; mounts and env are generated in `podman::run_args`. The shared
config layer is initialized by `agent::AgentLayer::initialize` under
`$XDG_DATA_HOME/skybox/agent/`.

Constraints this design keeps: `skybox-cli` has no egress crate or HTTP/TLS
stack (D14), the boundary stays rootless Podman + explicit mounts + optional
human-owned bridge (D12/D21/D22), `keep-id` remains fail-open (D1), persistent
session identity/reuse/lifecycle stays unchanged by default (D19), VM behavior
in `open` mode is unchanged, and no new host mounts, credentials, or runtime
package installs are introduced.

## Goals / Non-Goals

**Goals:**

- Make host-only network policy a validated, fingerprinted configuration value
  implemented solely through rootless pasta arguments and existing Podman
  argv, with no privileged host firewall or proxy machinery.
- Keep the default behavior byte-for-byte compatible for existing sessions
  and configs.
- Make ephemeral runs a per-invocation lifecycle over the existing runtime
  directory, with no persistent session data, shared auth exposure, bridge, or
  persistent record changes.
- Make the local Ollama workflow explicit in README without making skybox
  Ollama-specific.

**Non-Goals:**

- Running Ollama in the container (`--network=none`), GPU passthrough, or
  managing Ollama's service.
- Domain/IP allowlists, egress proxies, or host firewall rules; `host-only`
  closes off-host traffic and forwards explicit host-loopback ports only.
- Making the project tree, image layers, or Podman container storage
  ephemeral automatically.
- Ephemeral bridge capabilities, ephemeral session listing/attachment from a
  second process, or concurrent ephemeral runs for one project.

## Decisions

### 1. Network policy is an argv-level mode, not a host firewall

Add a `NetworkPolicy` value (mode `open` or `host-only` plus a list of
host-loopback TCP ports) resolved from config + launch flags and passed into
`ContainerSpec`; include it in `spec_fingerprint`. `open` keeps the existing
`--network=pasta:-T,<vm-range>` argument. `host-only` emits a pasta network
argument that:

- enables IPv4 only (`--ipv4-only`) so no IPv6 path exists;
- binds outbound sockets to host loopback (`-o,127.0.0.1`) so sockets cannot
  originate off-host traffic;
- disables DNS advertisement (`-D,none`), ICMP (`--no-icmp`), and UDP
  (`--no-udp`) so DNS/UDP/ICMP cannot become an exfiltration path;
- forwards each explicitly allowed host-loopback TCP port with `-T,<port>`, so
  container `127.0.0.1:<port>` reaches host `127.0.0.1:<port>` (for example
  Ollama on `11434`);
- omits the implicit VM SSH range. A VM guest has open egress, so mapping its
  SSH port into a `host-only` container would be a covert egress path; users
  who need VM access use `open` mode.

Podman assumes `--no-map-gw` for pasta, so the host gateway is not mapped by
default. The implementation must verify the combined pasta invocation on real
rootless Podman/pasta: multiple `-T` options accumulate into the forwarding
table, `-o,127.0.0.1` prevents off-host TCP/UDP/ICMP/DNS (including any
pasta DNS forwarding that Podman adds), and allowed host-loopback ports work.
If a supported pasta version disagrees, the implementation must fail closed
(refuse `host-only` with a clear diagnostic) rather than silently weaken the
mode; adjust the argv only if verification proves the equivalent restriction.

`host-only` is a network-namespace boundary, not a host-service firewall:
depending on host routing, host-local non-loopback addresses may still be
reachable; only off-host traffic is guaranteed blocked. Documentation states
that a host firewall is still required to isolate other host services.

**Alternatives considered:**

- **`--network=none` with Ollama in the container.** Strongest isolation, but
  requires image/startup/model-provisioning work, loses host GPU access, and
  is outside the chosen host-loopback workflow. Revisit if in-container LLM
  support becomes a goal.
- **HTTP proxy environment allowlist.** Advisory only; a prompt-injected
  agent can open raw sockets and bypass it. Rejected as a boundary.
- **Host nftables/firewalld rules.** Rootless Podman traffic originates from
  the user's pasta process; per-container rules need host privileges and
  distro-specific integration. Rejected.
- **slirp4netns `allow_host_loopback=true`.** Adds a helper dependency,
  still permits general egress, and has no hard destination filter. Rejected.
- **`--network=host`.** Exposes all host loopback and networks, opposite of
  the goal. Rejected.

**Reopen if:** rootless pasta on supported hosts cannot block off-host DNS or
other egress with these options, strict host-service allowlisting is required,
or in-container model serving becomes the preferred local model path.

### 2. Config and CLI surface

Add optional `network` (`"open"` default | `"host-only"`) and
`host_loopback_ports` (array of unique integers `1..=65535`) to
`config.json`, validated with all other config before any image or state work.
`skybox config get|set|unset --global network` edits the mode atomically via
the existing config CLI (get reports the default `open`; unset refuses when
unset). `skybox --network <mode>` overrides the effective mode for that launch,
and repeatable `--host-port <port>` replaces the configured host port list for
that launch; passing `--host-port` with effective `open` is refused. Flags stay
leading-only skybox flags as before.

`skybox opencode` one-off containers use the configured network policy; exec
into a matching running session container inherits that container's policy.
The effective policy participates in `skybox.config` fingerprinting, so a
mode/port change recreates the persistent container while preserving session
state.

**Alternatives considered:** storing a sticky network override in
`record.json` (touches the bridge-adjacent record schema and complicates
`skybox opencode` selection; config + per-launch flags suffice and config is
the durable policy); per-project network sections in config (not needed for
the local-model use case; would expand schema/validation); making host ports
a config CLI setting (the array/CSV syntax is awkward; config JSON and
`--host-port` cover it).

**Reopen if:** per-project network policy or sticky per-session network
overrides become required.

### 3. Ephemeral runs use dedicated runtime paths and a separate container identity

Ephemeral sessions live under `$XDG_RUNTIME_DIR/skybox/ephemeral/<ephemeral-id>/`
with `<ephemeral-id>` derived from the project session id (for example
`e-<session-id>`) and subdirectories for `data/` (`home/`, `worktrees/`),
`state/`, `runtime/` (mounted at `/run/skybox` read-only), and any bootstrap
config. The container is named from the ephemeral id
(`skybox-e-<session-id>`), so it never collides with a persistent container for
the same project. Ephemeral data is still mounted path-identically at its
runtime path, preserving the mount model (no synthetic paths) and leaving
persistent XDG data/state untouched. No persistent `record.json` is written;
the in-memory record supplies labels/exports only. Ephemeral sessions are
therefore absent from `skybox list`/`unmount`/`session delete` and from
`skybox opencode`'s known-session lookup.

The host runtime directory is normally a tmpfs (`/run/user/<uid>`); skybox does
not mount tmpfs itself. If `XDG_RUNTIME_DIR` falls back to a temp directory,
ephemeral data follows that documented fallback; README states the tmpfs
expectation and that swap can still contain tmpfs pages.

`--ephemeral` is a leading skybox flag. It refuses `--bridge` before image
preparation or state changes (bridge origins/audit/state are persistent), and
an explicit `--image` applies only to the run without reading or writing a
persistent image override. The persistent project record, container, and state
are neither consulted nor modified.

**Alternatives considered:**

- **Isolated XDG env wrapper on a user-mounted tmpfs.** Works today but
  requires manual tmpfs mounts and moves rootless Podman storage off disk,
  forcing image rebuilds and RAM-heavy storage; keep as documented manual
  workaround, not the built-in UX.
- **Delete ordinary disk-backed session state after exit.** Data touches disk
  and crashes leave secret state behind; rejected.
- **`podman run --rm` per chat invocation.** Avoids a named container but
  complicates the lifecycle and still needs the same mount/cleanup registry;
  named ephemeral container is simpler and keeps existing ensure/remove code.
- **Per-run random directory and container suffix.** Allows concurrent
  ephemeral runs but requires garbage collection/scanning of stale runs; a
  single deterministic ephemeral slot per project is enough for the use case.
  Reopen if concurrent ephemeral runs per project are needed.

### 4. Ephemeral cleanup, stale residue, and shared-layer isolation

Before creating an ephemeral session, any existing ephemeral container and
runtime directory for the project are removed so an interrupted previous run
cannot leak old state into a fresh run. On normal chat exit (success or
failure), the launcher removes the ephemeral container and all ephemeral
directories in a single cleanup path. Persistent session containers/state are
never touched. SIGKILL still leaves runtime residue until the next ephemeral
launch or runtime-directory teardown; the directory is on volatile storage and
the next launch cleans the container and files.

For the agent layer, ephemeral runs never call the persistent
`AgentLayer::initialize` or mount the persistent shared `auth.json`. If the
shared `config/opencode/` directory exists, it is mounted read-only as usual;
otherwise a bootstrap config is written under the ephemeral runtime directory
and mounted read-only. A fresh empty writable auth file is created under the
ephemeral directory and mounted at the image's auth placeholder path. This
keeps existing Ollama/provider configuration usable while preventing an
ephemeral run from creating or changing persistent shared files. `--bridge`
is refused, so no persistent origins/audit/bridge state is created. The
`skybox-mcp` shim and `skybox://exports` descriptor still work; no capability
bridge runs.

**Alternatives considered:** mounting the shared config directory directly and
letting bootstrap write persistent defaults (would create persistent files
from an ephemeral run); copying shared auth into the ephemeral run (exposes
existing persistent credentials to the session); disabling the shared config
(would make local Ollama configuration unavailable without duplicating it).
Reopen if ephemeral sessions need separate provider configuration UI or
ephemeral bridge support.

### 5. Documentation and verification

README gains a privacy/local-model section with valid `nu` examples:
`skybox config set --global network host-only`, setting
`host_loopback_ports` to `[11434]` (or
`skybox --network host-only --host-port 11434`), configuring OpenCode's
Ollama provider with `baseURL` `http://127.0.0.1:11434/v1`, and
`skybox --ephemeral`. It states that Ollama can keep its default host
`127.0.0.1:11434` listener because pasta forwards the container loopback to
host loopback, that `--bridge` is refused with `--ephemeral`, that host-only
is not a host-service firewall, that project/image cache persistence is
unchanged, and that tmpfs pages may be swapped. AGENTS invariants are updated
for the opt-in network policy and ephemeral storage exception.

Tests: fake-Podman integration/unit tests assert host-only argv (no VM range,
loopback-bound outbound, no IPv6/DNS/UDP/ICMP, explicit `-T` per port),
fingerprint sensitivity, validation/refusal before state changes, config CLI
set/get/unset, ephemeral paths/container identity/no persistent writes/no
bridge/no persistent auth/cleanup behavior, and persistent-session coexistence.
Real rootless Podman/pasta verification is recorded in tasks because fake
Podman cannot prove kernel/network behavior.

## Risks / Trade-offs

- **[Pasta/podman option compatibility]** → Verify the exact argv on real
  rootless Podman during implementation; fail closed with a diagnostic if the
  required option set is unavailable, and document the minimum behavior.
- **[DNS/pasta forwarding leak]** → `-D,none` plus `--no-udp` and loopback-bound
  outbound sockets are the design; real acceptance tests must explicitly test
  DNS and UDP/ICMP/TCP off-host attempts, including a UDP listener/responder,
  before treating host-only as closed.
- **[Host-local services still reachable]** → Document that host-only blocks
  off-host traffic, not every host-local service; users needing stronger
  host-service isolation use a host firewall. The spec only promises explicit
  host-loopback port forwarding and off-host denial.
- **[tmpfs swap/volatile residue]** → Document swap caveat; normal exit/stale
  launch cleanup removes runtime files. SIGKILL residue is confined to the
  runtime directory until cleanup/logout; no persistent XDG record/state is
  created.
- **[Persistent image/container layer]** → Image layers and Podman storage
  still live on disk; the ephemeral container writable layer is removed on
  cleanup. Document that this mode does not make image cache or project files
  ephemeral.
- **[Concurrent ephemeral runs]** → One deterministic ephemeral slot per
  project; a new launch treats prior residue as stale. Document single-run
  behavior; reopen if concurrent runs become needed.

## Migration Plan

No migration or data format change for existing persistent sessions: omitted
network config means `open`, and `--ephemeral` is opt-in. Existing records,
shared layers, images, and VMs are untouched. Rollback removes the new config
fields/flags and code paths; ephemeral directories are runtime-only and may be
deleted manually if a process was interrupted.
