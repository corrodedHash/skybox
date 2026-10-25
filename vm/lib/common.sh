# Shared constants and helpers for the vm/ spike (M0–M1).
#
# POSIX sh only; sourced by bin/vm-host-prep, bin/vm-boot, bin/vm-stop and
# build/base-image.sh. Design and rationale: docs/ideas/vm-boundary.md.

# --- layout ---------------------------------------------------------------
# Disk-backed, root-owned, readable by the human: QEMU runs as qemu-agent and
# must not own its own limits or the base image. Override for a scratch test
# (e.g. VM_ROOT=/tmp/opencode/vmroot), never inside the repo.
VM_ROOT=${VM_ROOT:-/var/lib/opencode-vm}
VM_IMG_DIR=$VM_ROOT/images
VM_RUN_DIR=$VM_ROOT/runs
VM_BASE=$VM_IMG_DIR/base.qcow2

# Per-run ssh keys live with the human, not with qemu-agent.
VM_STATE=${VM_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/opencode-vm}

# --- pinned base image ----------------------------------------------------
# Debian 13 (trixie) genericcloud, 2026-10-21 build. Dated URL: "latest" is not
# a pin. SHA512 is what Debian publishes (SHA512SUMS next to the image).
VM_BASE_URL=https://cloud.debian.org/images/cloud/trixie/20261021-2638/debian-13-genericcloud-amd64-20261021-2638.qcow2
VM_BASE_SHA512=16e0965312c56feb331049d45d2b1b5778f3f942a33d4300eedbb97527707f2bea87c0006f3e4cc7a25fadbff739c4e235a51fb9bcd1b66fd554f7f8e80ba45c
VM_BASE_SIZE=342294528

# --- guest defaults -------------------------------------------------------
VM_USER=qemu-agent
VM_SSH_PORT=${VM_SSH_PORT:-4097}   # 4096 is the live opencode-agent service
VM_MEM=${VM_MEM:-8G}
VM_MEM_HIGH=${VM_MEM_HIGH:-8500M}  # > guest size: guest pages are not reclaimable
VM_MEM_MAX=${VM_MEM_MAX:-9500M}    # the real ceiling; OOM kills the guest, not the host
VM_VCPUS=${VM_VCPUS:-4}
VM_DISK=${VM_DISK:-40G}
VM_BOOT_TIMEOUT=${VM_BOOT_TIMEOUT:-180}

# --- helpers --------------------------------------------------------------
DRY_RUN=${DRY_RUN:-0}

# sudo only when needed; empty means "run directly" (word-split on purpose).
SUDO=
[ "$(id -u)" -ne 0 ] && SUDO=sudo

say() { printf 'vm: %s\n' "$*"; }
warn() { printf 'vm: warning: %s\n' "$*" >&2; }
die() { printf 'vm: error: %s\n' "$*" >&2; exit 1; }

# A failed preflight check is fatal for a real run, informational for --dry-run.
fail() { if [ "$DRY_RUN" = 1 ]; then warn "$*"; else die "$*"; fi; }

have() { command -v "$1" >/dev/null 2>&1; }

# Print a script's leading comment block (the shebang excluded).
usage_header() {
    awk 'NR > 1 { if ($0 ~ /^#/) { sub(/^# ?/, ""); print; next } exit }' "$1"
}

# Run a command, or print it under --dry-run.
run() {
    if [ "$DRY_RUN" = 1 ]; then
        printf '+'
        printf ' %s' "$@"
        printf '\n'
    else
        "$@"
    fi
}

# ssh into the run's guest with the per-run key, never touching known_hosts.
vm_ssh() {
    _key=$1
    _port=$2
    shift 2
    ssh -o BatchMode=yes -o StrictHostKeyChecking=no \
        -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR \
        -o ConnectTimeout=3 -o IdentitiesOnly=yes \
        -i "$_key" -p "$_port" agent@127.0.0.1 "$@"
}

# A run id is a path component and a systemd unit name: keep it boring.
valid_id() {
    case $1 in
        ''|-*|*[!A-Za-z0-9-]*) return 1 ;;
    esac
    [ ${#1} -le 48 ]
}
