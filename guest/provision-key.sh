#!/usr/bin/env bash
# Prints the key that changes whenever the provisioned guest base must be
# rebuilt. The guest tools are deliberately excluded: the final image
# overlays the new binary onto the base.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
arch="${1:?usage: provision-key.sh ARCH [DEBIAN_SHA512]}"
sha="${2:-}"

{
    printf '%s\n%s\n' "$arch" "$sha"
    find "$root/guest" "$root/patches/hyprland" -type f \
        ! -path "$root/guest/tools/*" \
        ! -path "$root/guest/build-final-container.sh" \
        ! -path "$root/guest/provision-key.sh" \
        | LC_ALL=C sort \
        | while IFS= read -r file; do
            printf '%s\0' "${file#$root/}"
            cat "$file"
            printf '\0'
        done
} | shasum -a 256 | awk '{print $1}'
