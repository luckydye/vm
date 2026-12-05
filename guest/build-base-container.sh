#!/usr/bin/env bash
# Builds the provisioned guest base. Every final guest image is a small
# overlay of this disk, so package and tool installation happens only when
# the base inputs change.
set -euo pipefail

SOURCE_IMAGE="${1:-}"
OUTPUT_DIR=/output
SCRIPT_DIR=/opt/varmint

[ -n "$SOURCE_IMAGE" ] || { echo "error: source image path is required" >&2; exit 1; }
[ -f "$SOURCE_IMAGE" ] || { echo "error: missing source image: $SOURCE_IMAGE" >&2; exit 1; }

work_dir="$(mktemp -d /tmp/varmint-base.XXXXXX)"
trap 'rm -rf "$work_dir"' EXIT
base="$work_dir/base.qcow2"
stage="$work_dir/stage"
mkdir -p "$OUTPUT_DIR" "$stage"

# Grow the cloud image's 3 GB root to 8 GB, keeping the result as qcow2 so
# final images can use it as a read-only backing file.
qemu-img create -f qcow2 "$base" 8G >/dev/null
virt-resize --expand /dev/sda1 --output-format qcow2 "$SOURCE_IMAGE" "$base"

virt-customize --network -a "$base" \
    --copy-in "$SCRIPT_DIR/fex-install:/tmp" \
    --copy-in "$SCRIPT_DIR/hyprland-debs:/tmp" \
    --copy-in "$SCRIPT_DIR/rootfs:/tmp" \
    --run-command 'cp -a /tmp/fex-install/. / && cp -a /tmp/rootfs/. / && rm -rf /tmp/fex-install /tmp/rootfs' \
    --run-command '/usr/local/libexec/varmint-provision' \
    --run-command 'PATH="/usr/local/bin:$PATH"; missing=""; for command in Hyprland start-hyprland hyprctl wlrctl wtype Xwayland cc chromium curl e2fsck docker flock foot fsck git greetd sfdisk mise newgidmap newuidmap nft pasta podman resize2fs pkg-config pkill sgdisk sha256sum sshd stdbuf sudo glxinfo pactl pulseaudio udevadm squashfuse fusermount3 update-initramfs vulkaninfo wl-copy wl-paste vm; do command -v "$command" >/dev/null 2>&1 || missing="$missing $command"; done; [ -z "$missing" ] || { echo "missing required guest commands:$missing" >&2; exit 1; }' \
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

if virt-cat -a "$base" /etc/passwd | awk -F: '$3 >= 1000 && $3 < 65534 && $1 != "varmint" { found = 1 } END { exit !found }'; then
    echo "error: image contains a regular user besides varmint; expected a clean nocloud image" >&2
    exit 1
fi

mapfile -t roots < <(guestfish --ro -a "$base" <<'EOF_GUESTFISH'
run
inspect-os
EOF_GUESTFISH
)
[ "${#roots[@]}" -eq 1 ] || { echo "error: expected one root filesystem, found ${#roots[@]}" >&2; exit 1; }
root_device="${roots[0]}"
root_type="$(guestfish --ro -a "$base" <<EOF_GUESTFISH
run
vfs-type $root_device
EOF_GUESTFISH
)"
[ "$root_type" = ext4 ] || { echo "error: expected ext4 root at $root_device, found: $root_type" >&2; exit 1; }

guestfish --rw -a "$base" <<EOF_GUESTFISH
run
set-label $root_device varmint-root
EOF_GUESTFISH

boot_files="$(virt-ls -a "$base" /boot)"
kernel_name="$(printf '%s\n' "$boot_files" | grep '^vmlinuz-' | sort -V | tail -n 1)"
[ -n "$kernel_name" ] || { echo "error: no kernel found in /boot" >&2; exit 1; }
kernel_version="${kernel_name#vmlinuz-}"
initrd_name="initrd.img-$kernel_version"
printf '%s\n' "$boot_files" | grep -Fx "$initrd_name" >/dev/null \
    || { echo "error: missing matching initrd in /boot: $initrd_name" >&2; exit 1; }

virt-copy-out -a "$base" "/boot/$kernel_name" "$stage"
virt-copy-out -a "$base" "/boot/$initrd_name" "$stage"

# The host boots the guest with the copies it publishes, so /boot only
# wastes space in the disk image. guestfish's file commands need the root
# filesystem mounted first.
guestfish --rw -a "$base" <<EOF_GUESTFISH
run
mount $root_device /
rm /boot/$kernel_name
rm /boot/$initrd_name
umount-all
EOF_GUESTFISH
remaining="$(virt-ls -a "$base" /boot | grep -E '^(vmlinuz|initrd\.img)-' || true)"
[ -z "$remaining" ] || { echo "error: kernel or initrd still in /boot: $remaining" >&2; exit 1; }

virt-sparsify --in-place "$base"
install -m 0644 "$stage/$kernel_name" "$OUTPUT_DIR/Image"
install -m 0644 "$stage/$initrd_name" "$OUTPUT_DIR/initrd"
mv "$base" "$OUTPUT_DIR/base.qcow2"

printf '\nGuest base ready in %s\n' "$OUTPUT_DIR"
