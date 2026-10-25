#!/usr/bin/env sh
# base-image.sh — M1: fetch the pinned cloud image, verify it, install it
# read-only under $VM_ROOT/images.
#
# Idempotent: an existing base.qcow2 with the right hash is left alone.
# The download happens as you (not root); only the final install is promoted,
# and only when the destination is not writable by you.
#
#   ./vm/build/base-image.sh [--force] [--dry-run]
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/../lib/common.sh"

force=0
while [ $# -gt 0 ]; do
    case $1 in
        --force) force=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage_header "$0"; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

have curl || die "curl not found"
have sha512sum || die "sha512sum not found"
have qemu-img || die "qemu-img not found"

verify() { # verify <file> -> 0 if the pin matches
    _got=$(sha512sum "$1" | cut -d' ' -f1)
    [ "$_got" = "$VM_BASE_SHA512" ]
}

if [ -f "$VM_BASE" ] && [ "$force" = 0 ]; then
    if verify "$VM_BASE"; then
        say "base image up to date: $VM_BASE"
        exit 0
    fi
    warn "base image hash mismatch — refetching (use --force to silence this)"
fi

[ -d "$VM_IMG_DIR" ] || fail "$VM_IMG_DIR is missing; run vm/bin/vm-host-prep first"

tmp=$(mktemp -d "${TMPDIR:-/tmp}/opencode-vm-base.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM

say "downloading $VM_BASE_URL"
say "  ($((VM_BASE_SIZE / 1024 / 1024)) MiB, sha512 pinned)"
run curl -fL --retry 3 --connect-timeout 15 --progress-bar \
    -o "$tmp/base.qcow2" "$VM_BASE_URL"

# curl has already failed on HTTP errors; this catches truncation and drift.
say "verifying sha512"
if [ "$DRY_RUN" = 1 ]; then
    printf '+ sha512sum %s (compare with the pin)\n' "$tmp/base.qcow2"
else
    printf '%s  %s\n' "$VM_BASE_SHA512" "$tmp/base.qcow2" | sha512sum -c - \
        || die "sha512 mismatch: refusing to install (the pin or the mirror changed)"
    qemu-img info --output=json "$tmp/base.qcow2" | grep -q '"format": "qcow2"' \
        || die "download is not a qcow2 image"
fi

if [ -w "$VM_IMG_DIR" ]; then
    run install -m 0644 "$tmp/base.qcow2" "$VM_BASE"
else
    run $SUDO install -m 0644 "$tmp/base.qcow2" "$VM_BASE"
fi

say "installed: $VM_BASE"
say "next: ./vm/bin/vm-boot --dry-run, then ./vm/bin/vm-boot"
