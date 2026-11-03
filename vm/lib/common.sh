#!/usr/bin/env sh
# Shared constants and helpers for the vm/ MVP.
#
# POSIX sh only; sourced by bin/vm-up and bin/vm-down. The guest is a libvirt
# domain on the system connection: libvirt owns the QEMU process (and starts it
# as its own role account), so nothing here needs to fork a daemon, create a
# user, or wait for a unit.

# --- layout ---------------------------------------------------------------
# Root-owned and readable by the human. The base image is only ever opened
# read-only; the per-run overlay is yours to delete.
VM_ROOT=${VM_ROOT:-/var/lib/opencode-vm}
VM_IMG_DIR=$VM_ROOT/images
VM_RUN_DIR=$VM_ROOT/runs
VM_BASE=$VM_IMG_DIR/base.qcow2

# --- libvirt --------------------------------------------------------------
# The system connection, so the guest does not run as the human: a guest escape
# must not hold the human's ssh keys, because the human is the review gate.
# Every virsh call goes through sudo, which the human already uses here; that
# needs no `libvirt` group membership and no polkit rule.
LIBVIRT_URI=${LIBVIRT_URI:-qemu:///system}
VM_QEMU_USER=${VM_QEMU_USER:-libvirt-qemu}
VM_DOMAIN_PREFIX=${VM_DOMAIN_PREFIX:-opencode-vm}

# --- pinned base image ----------------------------------------------------
# Debian 13 (trixie) genericcloud, 2026-11-03 build. A dated URL is the pin:
# "latest" is not reproducible. The sha512 is the one in Debian's SHA512SUMS.
VM_BASE_URL=${VM_BASE_URL:-https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-amd64-20261103-2651.qcow2}
VM_BASE_SHA512=${VM_BASE_SHA512:-d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535}
VM_BASE_SIZE=${VM_BASE_SIZE:-341180416}

# --- guest defaults -------------------------------------------------------
VM_SSH_PORT=${VM_SSH_PORT:-4097}   # 4096 is the live opencode-agent service
VM_MEM=${VM_MEM:-4G}
VM_VCPUS=${VM_VCPUS:-4}
VM_DISK=${VM_DISK:-40G}
VM_BOOT_TIMEOUT=${VM_BOOT_TIMEOUT:-300}

# Per-run keys and the last-run marker live with the human.
VM_STATE=${VM_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/opencode-vm}

# Where the agent's copy of the key and its `ssh vm` block go.
VM_AGENT_USER=${VM_AGENT_USER:-opencode-agent}
VM_AGENT_HOME=${VM_AGENT_HOME:-$(getent passwd "$VM_AGENT_USER" 2>/dev/null | cut -d: -f6)}
[ -n "$VM_AGENT_HOME" ] || VM_AGENT_HOME=/var/lib/opencode-agent/home
VM_SSH_DIR=$VM_AGENT_HOME/.ssh/opencode-vm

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

# virsh on the system connection. Prints the equivalent command (including
# sudo) under --dry-run instead of prompting; callers that inspect output must
# guard with `[ "$DRY_RUN" = 0 ]`.
virsh_() {
    if [ "$DRY_RUN" = 1 ]; then
        printf '+ %svirsh -c %s' "${SUDO:+$SUDO }" "$LIBVIRT_URI"
        printf ' %s' "$@"
        printf '\n'
        return 0
    fi
    # LC_ALL=C: vm-down matches libvirt's "no such domain" message, so the
    # wording must not depend on the caller's locale.
    LC_ALL=C $SUDO virsh -c "$LIBVIRT_URI" "$@"
}

# ssh into the run's guest with the human's copy of the per-run key. Host key
# checking is off here on purpose: this copy is used before the host key has
# been pinned in the agent's known_hosts (vm-up does that afterwards).
vm_ssh() {
    _key=$1
    _port=$2
    shift 2
    ssh -o BatchMode=yes -o StrictHostKeyChecking=no \
        -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR \
        -o ConnectTimeout=3 -o IdentitiesOnly=yes \
        -i "$_key" -p "$_port" agent@127.0.0.1 "$@"
}

# A run id is a path component, a libvirt domain name and an ssh host alias
# suffix: keep it boring.
valid_id() {
    case $1 in
        ''|-*|*[!A-Za-z0-9-]*) return 1 ;;
    esac
    [ ${#1} -le 48 ]
}

# 4G / 512M -> megabytes. Integer sizes only; that is enough for QEMU.
to_mb() {
    case $1 in
        *[Gg]) echo $(( ${1%[Gg]} * 1024 )) ;;
        *[Mm]) echo "${1%[Mm]}" ;;
        *[Kk]) echo $(( ${1%[Kk]} / 1024 )) ;;
        *[0-9]) echo "$1" ;;
        *) die "bad size '$1' (use 512M, 4G, ...)" ;;
    esac
}
