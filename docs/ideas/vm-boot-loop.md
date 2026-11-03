# VM: the guest reset-loops under libvirt

Open. First seen 2026-11-03 on the maintainer's host (Ryzen 7 9700X, bare
metal, KVM, `nested=1`), run id `20261103-222926-1729`.

`vm-up` defines and starts the domain, then sits in `wait for ssh` for the full
300 s and fails. Nothing is wrong with ssh: the guest never reaches a kernel.

## Symptom

`serial.log` holds no kernel output at all. It is this, 662 times in five
minutes (~2 resets per second):

```
^[[H^[[J^[[1;1H  Booting `Debian GNU/Linux'
```

Each cycle is one firmware + GRUB pass and an immediate machine reset: SeaBIOS
prints nothing to serial, GRUB loads vmlinuz/initrd (it only prints `Booting`
after that succeeds), hands off, and the reset comes back before the kernel has
written a byte. `vm-up` can only time out.

Two facts narrow it down:

- **One QEMU process for the whole five minutes.** The reset is internal to the
  guest; libvirt is not restarting the domain.
- **The same overlay boots under plain QEMU.** With
  `-d int,cpu_reset`, that boot logs 8 `CPU Reset (CPU 0)` entries, all at
  `EIP=0000fff0` / `CR0=60000010` (the power-on state) and none after boot. So
  the base image, the overlay, the seed and the kernel are all fine.

## Ruled out, one run each

| Suspect | Result |
|---|---|
| pinned base image / overlay / seed | verifies, boots |
| kernel has no `console=ttyS0` | it prints on serial in the plain-QEMU boot |
| `-cpu host` on Zen 5 | boots |
| `-cpu host,migratable=off` — what `<cpu mode='host-passthrough' check='none' migratable='off'/>` becomes | boots |

That last one matters: `migratable=off` unmasks `svm`/`x2apic`/`invtsc`/
`tsc-deadline`, and the guest still boots with them, so the CPU model is not
the cause.

## Remaining suspects

Something in libvirt's *device and argument* set, none of which the plain-QEMU
repro has: `-nodefaults`, six `-device pcie-root-port`, `-device qemu-xhci`,
`virtio-balloon-pci`, `virtio-rng-pci`, the seed as
`-device ide-cd,bus=ide.0` (note: the command line has no `ich9-ahci`, so there
is no SATA controller), `-boot strict=on`, `-blockdev` with
`discard=unmap`/`auto-read-only`, `-m size=… -object memory-backend-ram`,
`-add-fd`/`-chardev file,/dev/fdset/0`, `-sandbox on,…`.

## Next step

Capture the exception from a *libvirt* run, not another guess. The project
checkout holds `domain-debug.xml`: the same domain with the `qemu:commandline`
namespace adding `-d int,cpu_reset` and `-D` into the run dir (schema-checked
with `virt-xml-validate`; recreate it from the run dir's `domain.xml` if it is
gone — it adds nothing else). With the manual QEMU stopped:

```nu
sudo virsh -c qemu:///system define /var/lib/opencode-agent/coding/skybox/domain-debug.xml
sudo virsh -c qemu:///system start opencode-vm-20261103-222926-1729
# wait ~10 s
sudo virsh -c qemu:///system destroy opencode-vm-20261103-222926-1729
sudo virsh -c qemu:///system undefine opencode-vm-20261103-222926-1729
```

Then read `/var/lib/opencode-vm/runs/20261103-222926-1729/qemu-debug.log`: the
exception type and the RIP at each reset say whether this is a triple fault at
kernel entry, and where.

If that is inconclusive, bisect from the working plain-QEMU line by adding
libvirt's blocks one at a time (`-nodefaults` + the pcie-root-ports first, the
`ide-cd` seed second). Each run is ~20 s.

The run dir from the failed boot is still on disk (`vm-down <id> --keep`), so
none of this needs a fresh download or a new key.

## Incidental findings from the same session

1. `vm/lib/domain.xml.in`'s header comment uses the same `@ID@`/`@DOMAIN@`/
   `@PORT@` placeholders the renderer substitutes, so the rendered XML says
   "20261103-…, opencode-vm-…, /var/lib/… are substituted per run". Cosmetic,
   but it shows the template syntax has no escape: render only the body, or use
   different markers in the comment.
2. `vm/README.md`'s install line omits `qemu-img`, while preflight's hint names
   it (`sudo pacman -S --needed qemu-img`). Make the two agree.
3. The agent sandbox has its own `/dev` (no `/dev/kvm`) **and its own `/tmp`**:
   a `-D /tmp/…` log is not readable by the agent even though it is the same
   host. Point any debug output at `/var/lib/opencode-vm/runs/<id>/`, which the
   agent can read.
4. Host-side file creation inside the coding root failed with `EOVERFLOW`:
   `sudo cat … > /var/lib/opencode-agent/coding/skybox/libvirt-qemu.log`.
   Writes to existing files work, creates do not — the signature D1 describes
   for a stale idmap, and `skybox` itself warns about it ("an old idmap keeps
   failing file creation with EOVERFLOW"). Most likely a long-running shell
   holding a pre-upgrade mount namespace; retest from a fresh shell before
   filing it as a bug.
5. `vm-up` asks for no password on a host with a warm sudo timestamp (preflight
   runs `sudo -v` first), which is expected — the privileged `install`/`virsh`
   calls all went through.
