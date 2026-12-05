#!/usr/bin/env bash
# Assembles the final guest disk from the provisioned base and the current
# guest binary, then compresses it for distribution.
set -euo pipefail

BASE_DIR="${1:-/base}"
OUTPUT_DIR=/output
SCRIPT_DIR=/opt/varmint
ZSTD_LEVEL="${ZSTD_LEVEL:-15}"
PUBLISH_DIR=""

for file in base.qcow2 Image initrd; do
    [ -s "$BASE_DIR/$file" ] || { echo "error: missing $BASE_DIR/$file" >&2; exit 1; }
done

work_dir="$(mktemp -d /tmp/varmint-image.XXXXXX)"
trap 'rm -rf "$work_dir"; [ -z "$PUBLISH_DIR" ] || rm -rf "$PUBLISH_DIR"' EXIT
overlay="$work_dir/image.qcow2"
raw="$work_dir/image.raw"
mkdir -p "$OUTPUT_DIR"

# The base stays read-only; only the new guest binary is in the overlay.
qemu-img create -f qcow2 -F qcow2 -b "$BASE_DIR/base.qcow2" "$overlay"
binary="$work_dir/vm"
cp "$SCRIPT_DIR/rootfs/usr/local/bin/vm" "$binary"
strip "$binary"
virt-copy-in -a "$overlay" "$binary" /usr/local/bin
qemu-img convert -O raw "$overlay" "$raw"

PUBLISH_DIR="$(mktemp -d "$OUTPUT_DIR/.partial.XXXXXX")"
cp "$BASE_DIR/Image" "$BASE_DIR/initrd" "$PUBLISH_DIR/"
zstd -T0 -"$ZSTD_LEVEL" -f "$raw" -o "$PUBLISH_DIR/varmint-debian.raw.zst"
printf 'url=%s\nsha512=%s\n' "${SOURCE_URL:-unknown}" "${SOURCE_SHA512:-unknown}" > "$PUBLISH_DIR/SOURCE"
sha256sum \
    "$PUBLISH_DIR/Image" \
    "$PUBLISH_DIR/initrd" \
    "$PUBLISH_DIR/varmint-debian.raw.zst" \
    | sed "s#$PUBLISH_DIR/##" \
    > "$PUBLISH_DIR/SHA256SUMS"

if [ -n "${HOST_UID:-}" ] && [ -n "${HOST_GID:-}" ]; then
    chown "$HOST_UID:$HOST_GID" \
        "$PUBLISH_DIR/Image" \
        "$PUBLISH_DIR/initrd" \
        "$PUBLISH_DIR/varmint-debian.raw.zst" \
        "$PUBLISH_DIR/SHA256SUMS" \
        "$PUBLISH_DIR/SOURCE" 2>/dev/null || true
fi

for artifact in Image initrd varmint-debian.raw.zst SHA256SUMS SOURCE; do
    mv -f "$PUBLISH_DIR/$artifact" "$OUTPUT_DIR/$artifact"
done

printf '\nGuest image ready in %s\n' "$OUTPUT_DIR"
