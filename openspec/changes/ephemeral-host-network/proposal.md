# Proposal

## Why

Working with sensitive project data and a local model currently runs against two
defaults in skybox: every session persists its home, histories, worktrees, and
host state under the XDG directories, and session containers have open network
egress. A user who wants to keep a run ephemeral and avoid off-host exfiltration
has to hand-roll isolated XDG directories with a tmpfs mount and manually
construct Podman network arguments.

The local-model case does not require internet egress. If Ollama runs on the
host loopback, the container needs only an explicitly forwarded host-loopback
port (for example `11434`), while all off-host traffic can be blocked. Adding
opt-in network modes and an ephemeral session mode makes that a supported
skybox workflow without changing the default open, persistent session model.

## What Changes

- Add a configurable network policy with an `open` default (existing behavior)
  and a `host-only` mode. `host-only` blocks off-host IPv4/IPv6, DNS, UDP, and
  ICMP traffic through rootless pasta while allowing only explicitly listed
  host-loopback TCP ports to be forwarded into the container. The default
  `open` mode keeps the existing VM SSH range mapping; `host-only` does not
  implicitly forward the VM range.
- Expose the network policy through `$XDG_CONFIG_HOME/skybox/config.json`
  (`network`, `host_loopback_ports`), `skybox config get|set|unset --global
  network`, and per-launch `skybox --network <open|host-only>` /
  repeatable `--host-port <port>` flags. Validate values before any state or
  container change and include the effective network policy in the container
  fingerprint so a policy change recreates the container.
- Add `skybox --ephemeral`: run a fresh session whose data (`home/`,
  `worktrees/`, and an ephemeral auth file) and host state live under the
  runtime directory (normally tmpfs), not under the persistent XDG data/state
  roots. The container is removed and the ephemeral directories are deleted
  when the chat exits or the run is unmounted; stale ephemeral residue is
  cleaned on the next ephemeral launch. Persistent sessions, shared config,
  the project tree, and the Podman image cache are not changed by an ephemeral
  run.
- Ephemeral runs use the shared agent config read-only but never mount or write
  the persistent shared `auth.json`; the capability bridge is refused with
  `--ephemeral` because bridge state, origins, and audit logs are persistent.
  Ephemeral sessions are not registered in the persistent session record/list.
- Document the local Ollama setup (`OLLAMA_HOST=127.0.0.1:11434`, OpenCode
  provider `baseURL` `http://127.0.0.1:11434/v1`, and a host-only launch with
  `--host-port 11434`).
- **Decisions:** this change narrows the containerized-skybox non-goal "no
  container egress filtering" to an opt-in host-only mode while keeping the
  default open; narrows the persistent-session-state requirement with an
  opt-in ephemeral mode; and narrows the VM pasta port mapping so `host-only`
  omits the VM SSH range. It keeps D1/`keep-id`, D12/D21/D22 (bridge and fixed
  verbs; ephemeral refuses the bridge), D14 (no egress crate or HTTP/TLS stack
  in `skybox-cli`), D17 (version source), and the VM rules in `open` mode.
- **Out of scope:** running Ollama inside the session container or adding
  `--network=none`, GPU passthrough, domain/IP allowlists beyond explicit
  host-loopback TCP ports, host firewall management, removing or isolating the
  Podman image cache, making the project tree ephemeral, ephemeral bridge
  capabilities, and new agent harnesses.

## Capabilities

### New Capabilities

- `session-network-policy`: network modes, host-loopback port allowlisting,
  off-host egress denial guarantees, validation, fingerprinting, and the
  interaction with VM forwarding and one-off containers.
- `ephemeral-sessions`: `skybox --ephemeral` lifecycle, runtime-directory
  storage, cleanup on exit/unmount and stale cleanup, shared-config/auth
  behavior, bridge refusal, and coexistence with persistent sessions.

### Modified Capabilities

- `container-sessions`: session-state location and persistence requirements are
  qualified for opt-in ephemeral sessions, and session containers must honor
  the effective network policy while preserving the default open behavior.

## Impact

- **Code:** `crates/skybox-cli/src/{main.rs,paths.rs,podman.rs,session.rs,config.rs,config_cli.rs}` and
  tests in `crates/skybox-cli/tests/container_sessions.rs`; unit tests in the
  touched CLI modules.
- **No changes:** `skybox-bridge`, `skybox-mcp`, `skybox-policy`,
  `skybox-egress`, `skybox-proto`, `skybox-types`, `vm/`, `packaging/`,
  `flake.nix`, `nix/`, or the product version. Packaging/release metadata is
  intentionally untouched by this change.
- **Docs/specs:** `README.md`, `AGENTS.md`, and the delta specs/design in this
  change. Shell examples remain valid nushell.
