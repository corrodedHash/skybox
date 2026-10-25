# vm/ — disposable KVM guest (M0–M1 spike)

A spike, not a feature. It boots one pinned Debian cloud image as a dedicated
`qemu-agent` uid with a memory cap and default-deny egress, and hands you ssh.
No relay, no LLM shim, no cache share yet — those are M3–M7 in
[docs/ideas/vm-boundary.md](../docs/ideas/vm-boundary.md), which is the design
(and the list of things this spike deliberately does not decide).

**Nothing here ships in the package** (`packaging/PKGBUILD`), so it needs no
`pkgrel` bump.

## Who runs what

The agent's own sandbox has no `/dev/kvm` and no capabilities, so it can write
and review this tree but cannot boot it. **M0 and M1 are human steps**; the
scripts are written to be read as much as run (`--dry-run` prints every
command, including the promoted ones).

## M0 — host prep (once)

```nu
sudo pacman -S --needed cloud-image-utils
```

Already present here: `qemu-desktop` 11.1.2, `virtiofsd` 1.14.0,
`zram-generator`, `podman`, `edk2-ovmf`. `cloud-image-utils` is the one missing
piece (`cloud-localds` builds the cloud-init seed).

Then create the users, directories and the egress table — read it first with
`--dry-run`:

```nu
./vm/bin/vm-host-prep --dry-run
./vm/bin/vm-host-prep
```

What it does: creates `/var/lib/opencode-vm/{images,runs}` (`0755`, root),
creates the `qemu-agent` / `llm-proxy` / `relay` system users (`nologin`,
no home), and loads `vm/nft/agent-vm.nft` (default-deny egress for uid
`qemu-agent` only; the table is inert until a guest runs).

`qemu-agent` does *not* need to be added to the `kvm` group — the unit passes
`SupplementaryGroups=kvm`, which is the permission QEMU actually needs.

## M1 — boot it

```nu
./vm/build/base-image.sh    # 326 MiB, sha512-pinned; idempotent
./vm/bin/vm-boot --dry-run  # see the exact systemd-run + QEMU line
./vm/bin/vm-boot
```

`vm-boot` prints the boot time, the ssh command, and the console log path. It
does per run:

1. a per-run ed25519 key in `~/.local/state/opencode-vm/keys/<id>/` (the guest
   gets only the public half);
2. a rendered cloud-init seed (`agent` user, `sudo` inside the guest is fine);
3. a qcow2 overlay backed by the read-only base;
4. a **transient system service** `opencode-vm-<id>` running QEMU as
   `qemu-agent`, with `MemoryHigh`/`MemoryMax` and `SupplementaryGroups=kvm`.
   `systemd-run --user` would run QEMU as *you* and silently void the nft
   `skuid` rules — that is why this is `--system --uid`;
5. waits for ssh on `127.0.0.1:4097` (4096 belongs to the live
   `opencode-agent` service).

Then measure E1:

```nu
ssh -i ~/.local/state/opencode-vm/keys/<id>/id_ed25519 -p 4097 agent@127.0.0.1 'cloud-init status; free -m'
systemctl show -p MemoryCurrent opencode-vm-<id>
```

Egress check (the nft table is loaded, so this must fail **fast**, not hang):

```nu
ssh -i ~/.local/state/opencode-vm/keys/<id>/id_ed25519 -p 4097 agent@127.0.0.1 'curl -m5 -sS -o /dev/null https://example.com; echo rc=$?'
```

Tear down (destroys the overlay and the key):

```nu
./vm/bin/vm-stop            # last run
./vm/bin/vm-stop <id> --keep   # keep run dir + key for debugging
```

## What M1 is meant to answer

- **Cold boot time** (printed; the E1 number that decides coexist vs replace).
- **Idle RSS / guest memory** (`MemoryCurrent`; `opencode serve` alone is
  ~429 MiB, so expect ~0.6–0.9 GB once M2 runs the agent in the guest).
- **Whether `-machine q35` + SeaBIOS boots the Debian image** (it should;
  OVMF is the fallback).
- **Whether the nft rule breaks anything the guest needs** (it should not:
  ssh into the guest is inbound hostfwd, not egress).

## Troubleshooting

| Symptom | Check |
|---|---|
| `vm-boot` dies on preflight | the message names the missing piece; `--dry-run` reports all of them at once |
| unit fails immediately | `sudo journalctl -u opencode-vm-<id> -n 50 --no-pager` |
| no ssh, no error | `vm-boot` tails `runs/<id>/serial.log` on timeout; look for cloud-init's `final_message` |
| black screen / no boot output | SeaBIOS should work for `genericcloud`; if not, add OVMF (`edk2-ovmf` is installed): a pflash `OVMF_CODE.4m.fd` + a copy of `OVMF_VARS.4m.fd`, and retry |
| port 4097 busy | `--port 4098` (and remember `vm-stop` reads the port from `meta.env`) |
| want a clean slate | `sudo nft delete table inet agent-vm` removes the egress rules; `vm-stop --keep` then delete the run dir manually |

## Deliberately missing (M2+)

Runtime `opencode`/`podman` in the guest (M2), relay sshd + per-run git key
(M3), virtiofs package caches (M4 — mandatory before egress is closed, because
packages can then only come from the image or the cache), LLM key shim and the
tightened egress set (M5), the permanent `opencode-vm@.service` template (M7),
`agent-vm gc`, and the client-in-guest decision (ssh + TUI is the M2 default).

## Safety notes

- The guest holds only the **public** half of a per-run key; the private key
  stays under `~/.local/state/opencode-vm/` and is deleted with the run.
- Run directories belong to `qemu-agent`; you can read `serial.log` (0644) but
  not rewrite the overlay.
- The nft table affects **only** uid `qemu-agent`. Your own traffic is
  untouched.
- `vm-stop` is destructive by design; use `--keep` when you want the evidence.
