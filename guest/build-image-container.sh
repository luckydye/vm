#!/usr/bin/env bash
set -euo pipefail

SOURCE_IMAGE="${1:-}"
OUTPUT_DIR=/output
SCRIPT_DIR=/opt/varmint
ZSTD_LEVEL="${ZSTD_LEVEL:-15}"
PUBLISH_DIR=""

[ -n "$SOURCE_IMAGE" ] || { echo "error: source image path is required" >&2; exit 1; }
[ -f "$SOURCE_IMAGE" ] || { echo "error: missing source image: $SOURCE_IMAGE" >&2; exit 1; }

work_dir="$(mktemp -d /tmp/varmint-guest.XXXXXX)"
trap 'rm -rf "$work_dir"; [ -z "$PUBLISH_DIR" ] || rm -rf "$PUBLISH_DIR"' EXIT
work_image="$work_dir/varmint-debian.raw"
stage="$work_dir/stage"
mkdir -p "$OUTPUT_DIR" "$stage"

# When only the guest tools changed, everything below /usr/local/bin is the
# same as the image already published. Unpack it, replace the one binary and
# pack it again instead of repeating the provisioning.
if [ "${FAST:-0}" = 1 ] && [ -s "$OUTPUT_DIR/varmint-debian.raw.zst" ]; then
    echo "== reuse the provisioned image =="
    zstd -d -T0 -f "$OUTPUT_DIR/varmint-debian.raw.zst" -o "$work_image"
    virt-copy-in -a "$work_image" "$SCRIPT_DIR/rootfs/usr/local/bin/vm" /usr/local/bin
    virt-sparsify --in-place "$work_image"
    PUBLISH_DIR="$(mktemp -d "$OUTPUT_DIR/.partial.XXXXXX")"
    zstd -T0 -"$ZSTD_LEVEL" -f "$work_image" -o "$PUBLISH_DIR/varmint-debian.raw.zst"
    cp "$OUTPUT_DIR/Image" "$OUTPUT_DIR/initrd" "$PUBLISH_DIR/"
    printf 'url=%s\nsha512=%s\n' "${SOURCE_URL:-unknown}" "${SOURCE_SHA512:-unknown}" > "$PUBLISH_DIR/SOURCE"
    sha256sum "$PUBLISH_DIR/Image" "$PUBLISH_DIR/initrd" "$PUBLISH_DIR/varmint-debian.raw.zst" \
        | sed "s#$PUBLISH_DIR/##" > "$PUBLISH_DIR/SHA256SUMS"
    for artifact in Image initrd varmint-debian.raw.zst SHA256SUMS SOURCE; do
        mv -f "$PUBLISH_DIR/$artifact" "$OUTPUT_DIR/$artifact"
    done
    if [ -n "${HOST_UID:-}" ] && [ -n "${HOST_GID:-}" ]; then
        chown "$HOST_UID:$HOST_GID" "$OUTPUT_DIR/varmint-debian.raw.zst" "$OUTPUT_DIR/SHA256SUMS" 2>/dev/null || true
    fi
    exit 0
fi

# The cloud image's 3 GB root cannot hold the desktop. virt-resize reads the
# qcow2 directly, so the intermediate raw copy is unnecessary.
truncate -s 8G "$work_image"
virt-resize --expand /dev/sda1 "$SOURCE_IMAGE" "$work_image"

virt-customize --network -a "$work_image" \
    --copy-in "$SCRIPT_DIR/fex-install:/tmp" \
    --copy-in "$SCRIPT_DIR/hyprland-debs:/tmp" \
    --copy-in "$SCRIPT_DIR/rootfs:/tmp" \
    --run-command 'cp -a /tmp/fex-install/. / && cp -a /tmp/rootfs/. / && rm -rf /tmp/fex-install /tmp/rootfs' \
    --run-command '/usr/local/libexec/varmint-provision' \
    --run-command 'PATH="/usr/local/bin:$PATH"; missing=""; for command in Hyprland start-hyprland hyprctl wlrctl wtype Xwayland cc chromium curl e2fsck docker flock foot fsck git greetd growpart mise newgidmap newuidmap nft pasta podman resize2fs pkg-config pkill sgdisk sha256sum sshd stdbuf sudo glxinfo pactl pulseaudio udevadm squashfuse fusermount3 update-initramfs vulkaninfo wl-copy wl-paste vm; do command -v "$command" >/dev/null 2>&1 || missing="$missing $command"; done; [ -z "$missing" ] || { echo "missing required guest commands:$missing" >&2; exit 1; }' \
    --run-command 'if command -v python3 >/dev/null 2>&1 || ls /usr/bin/python3* /usr/local/bin/python3* >/dev/null 2>&1; then echo "python3 is still installed in the guest" >&2; exit 1; fi; leftovers="$(ls -d /usr/lib/python3* /usr/share/python3* /etc/python3* /usr/bin/pydoc3* /usr/bin/2to3* /usr/lib/*/libpython3* /usr/lib/locale/locale-archive 2>/dev/null || true)"; [ -z "$leftovers" ] || { echo "python3 leftovers: $leftovers" >&2; exit 1; }; if command -v man >/dev/null 2>&1; then echo "man-db is still installed in the guest" >&2; exit 1; fi; test -x /usr/local/bin/vm && test -f /etc/systemd/network/20-varmint.network' \
    --run-command 'for initrd in /boot/initrd.img-*; do listing="$(lsinitramfs "$initrd")"; printf "%s\n" "$listing" | grep -Eq "(^|/)sbin/fsck$" && printf "%s\n" "$listing" | grep -Eq "(^|/)sbin/e2fsck$" && printf "%s\n" "$listing" | grep -Eq "(^|/)sbin/fsck.ext4$" || { echo "initramfs is missing ext4 fsck tools: $initrd" >&2; exit 1; }; done' \
    --run-command '[ "$(dpkg --print-architecture)" != arm64 ] || { command -v FEXBash >/dev/null && test -f /usr/share/fex-emu/GuestThunks/libvulkan-guest.so && test -f /usr/lib/aarch64-linux-gnu/fex-emu/HostThunks/libvulkan-host.so && test -f /usr/lib/aarch64-linux-gnu/fex-emu/HostThunks_32/libvulkan-host.so; }' \
    --run-command '[ "$(dpkg --print-architecture)" != arm64 ] || { test -x /usr/local/bin/FEX && test "$(readlink /usr/local/bin/FEXBash)" = FEX && test "$(readlink /usr/local/bin/FEXRootFSFetcher)" = FEX && test ! -e /home/varmint/.local/share/fex-emu/RootFS; }' \
    --run-command '[ "$(dpkg --print-architecture)" != amd64 ] || for initrd in /boot/initrd.img-*; do lsinitramfs "$initrd" | grep -q "/virtio_mmio.ko" || { echo "initramfs is missing virtio_mmio: $initrd" >&2; exit 1; }; done' \
    --run-command 'test -f /home/varmint/.config/hypr/hyprland.conf && test -f /home/varmint/.config/hypr/varmint-appearance.conf && test -x /usr/local/libexec/varmint-appearance && grep -q "^exec-once = /usr/local/bin/vm clipboard$" /home/varmint/.config/hypr/hyprland.conf && grep -q "^ExecStart=/usr/local/bin/vm agent$" /etc/systemd/system/varmint-agent.service' \
    --run-command 'test -f /usr/local/share/varmint/AGENTS.md && test -x /usr/local/libexec/varmint-instructions && grep -q "^# Environment$" /home/varmint/.claude/CLAUDE.md && cmp -s /home/varmint/.claude/CLAUDE.md /home/varmint/.codex/AGENTS.md && cmp -s /home/varmint/.claude/CLAUDE.md /home/varmint/.config/opencode/AGENTS.md' \
    --run-command 'test -x /usr/lib/systemd/system-generators/zram-generator && test -f /etc/systemd/zram-generator.conf' \
    --run-command 'grep -q "^varmint:" /etc/subuid && grep -q "^varmint:" /etc/subgid' \
    --run-command 'systemctl enable varmint-grow-root.service varmint-reclaim.timer' \
    --run-command 'passwd -l root' \
    --run-command 'printf "vm\n" > /etc/hostname' \
    --run-command 'truncate -s 0 /etc/machine-id' \
    --run-command 'rm -f /var/lib/dbus/machine-id /etc/ssh/ssh_host_* /usr/local/libexec/varmint-provision' \
    --run-command 'rm -rf /var/lib/cloud/* /etc/systemd/system/getty@tty1.service.d /etc/systemd/system/serial-getty@*.service.d' \
    --run-command 'apt-get clean && rm -rf /var/lib/apt/lists/* /var/log/*.log /var/log/journal/*'

if virt-cat -a "$work_image" /etc/passwd | awk -F: '$3 >= 1000 && $3 < 65534 && $1 != "varmint" { found = 1 } END { exit !found }'; then
    echo "error: image contains a regular user besides varmint; expected a clean nocloud image" >&2
    exit 1
fi

mapfile -t roots < <(guestfish --ro -a "$work_image" <<'EOF_GUESTFISH'
run
inspect-os
EOF_GUESTFISH
)
[ "${#roots[@]}" -eq 1 ] || { echo "error: expected one root filesystem, found ${#roots[@]}" >&2; exit 1; }
root_device="${roots[0]}"
root_type="$(guestfish --ro -a "$work_image" <<EOF_GUESTFISH
run
vfs-type $root_device
EOF_GUESTFISH
)"
[ "$root_type" = ext4 ] || { echo "error: expected ext4 root at $root_device, found: $root_type" >&2; exit 1; }

guestfish --rw -a "$work_image" <<EOF_GUESTFISH
run
set-label $root_device varmint-root
EOF_GUESTFISH

boot_files="$(virt-ls -a "$work_image" /boot)"
kernel_name="$(printf '%s\n' "$boot_files" | grep '^vmlinuz-' | sort -V | tail -n 1)"
[ -n "$kernel_name" ] || { echo "error: no kernel found in /boot" >&2; exit 1; }
kernel_version="${kernel_name#vmlinuz-}"
initrd_name="initrd.img-$kernel_version"
printf '%s\n' "$boot_files" | grep -Fx "$initrd_name" >/dev/null \
    || { echo "error: missing matching initrd in /boot: $initrd_name" >&2; exit 1; }

virt-copy-out -a "$work_image" "/boot/$kernel_name" "$stage"
virt-copy-out -a "$work_image" "/boot/$initrd_name" "$stage"

# The host boots the guest with the copies in dist/, so /boot only wastes space.
guestfish --rw -a "$work_image" <<EOF_GUESTFISH
run
rm /boot/$kernel_name
rm /boot/$initrd_name
EOF_GUESTFISH
remaining="$(virt-ls -a "$work_image" /boot | grep -E '^(vmlinuz|initrd\.img)-' || true)"
[ -z "$remaining" ] || { echo "error: kernel or initrd still in /boot: $remaining" >&2; exit 1; }

PUBLISH_DIR="$(mktemp -d "$OUTPUT_DIR/.partial.XXXXXX")"
install -m 0644 "$stage/$kernel_name" "$PUBLISH_DIR/Image"
install -m 0644 "$stage/$initrd_name" "$PUBLISH_DIR/initrd"

# Deleted files leave their data in free blocks, which zstd would compress too.
virt-sparsify --in-place "$work_image"
zstd -T0 -"$ZSTD_LEVEL" -f "$work_image" -o "$PUBLISH_DIR/varmint-debian.raw.zst"
sha256sum \
    "$PUBLISH_DIR/Image" \
    "$PUBLISH_DIR/initrd" \
    "$PUBLISH_DIR/varmint-debian.raw.zst" \
    | sed "s#$PUBLISH_DIR/##" \
    > "$PUBLISH_DIR/SHA256SUMS"
printf 'url=%s\nsha512=%s\n' "${SOURCE_URL:-unknown}" "${SOURCE_SHA512:-unknown}" > "$PUBLISH_DIR/SOURCE"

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

printf '\nGuest runtime ready in %s\n' "$OUTPUT_DIR"
