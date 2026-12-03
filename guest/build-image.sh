#!/usr/bin/env bash
# Builds the guest runtime: a provisioned base disk plus a final image that
# only replaces the guest binary. The base is rebuilt when its inputs change;
# the final assembly is quick and runs on every build.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUTPUT_DIR="$ROOT/build/guest"
CACHE_DIR="$ROOT/build/cache/guest"
BASE_CACHE="$CACHE_DIR/base"
BASE_KEY_FILE="$BASE_CACHE/key"
# The guest runs the host's architecture: arm64 on Macs and arm64 Linux, amd64 on x86-64 Linux.
case "${GUEST_ARCH:-$(uname -m)}" in
  arm64|aarch64) GUEST_ARCH=arm64 ;;
  amd64|x86_64) GUEST_ARCH=amd64 ;;
  *) echo "error: unsupported guest architecture: ${GUEST_ARCH:-$(uname -m)}" >&2; exit 1 ;;
esac
BUILDER_IMAGE="varmint-guest-builder:trixie-$GUEST_ARCH"
# Debian stopped publishing the nocloud variant in releases after 20261103-2651.
# Pin the last release that has it; the generic variant ships cloud-init.
DEBIAN_RELEASE="${DEBIAN_RELEASE:-20261103-2651}"
DEBIAN_BASE_URL="${DEBIAN_BASE_URL:-https://cloud.debian.org/images/cloud/trixie/$DEBIAN_RELEASE}"
DEBIAN_IMAGE_NAME="${DEBIAN_IMAGE_NAME:-debian-13-nocloud-$GUEST_ARCH-$DEBIAN_RELEASE.qcow2}"
SOURCE_IMAGE="$CACHE_DIR/$DEBIAN_IMAGE_NAME"
STAMP="$OUTPUT_DIR/.build-stamp"

INPUTS=(
  "$SCRIPT_DIR"
  "$ROOT/patches/hyprland"
)
OUTPUTS=(
  "$OUTPUT_DIR/Image"
  "$OUTPUT_DIR/initrd"
  "$OUTPUT_DIR/varmint-debian.raw.zst"
  "$OUTPUT_DIR/SHA256SUMS"
  "$OUTPUT_DIR/SOURCE"
)

command -v shasum >/dev/null 2>&1 || { echo "error: shasum is required" >&2; exit 1; }
command -v curl >/dev/null 2>&1 || { echo "error: curl is required" >&2; exit 1; }

mkdir -p "$CACHE_DIR" "$OUTPUT_DIR" "$BASE_CACHE"
sums="$CACHE_DIR/SHA512SUMS"
sums_partial="$sums.partial.$$"
image_partial="$SOURCE_IMAGE.partial.$$"
trap 'rm -f "$sums_partial" "$image_partial"' EXIT

printf '\n== fetch Debian image checksum ==\n'
curl --fail --location --retry 3 --retry-delay 2 \
  --output "$sums_partial" \
  "$DEBIAN_BASE_URL/SHA512SUMS"
mv "$sums_partial" "$sums"

expected_sha512="$(awk -v name="$DEBIAN_IMAGE_NAME" '
  {
    file = $2
    sub(/^\*/, "", file)
    sub(/^\.\//, "", file)
    if (file == name) {
      print $1
      exit
    }
  }
' "$sums")"
[ -n "$expected_sha512" ] || { echo "error: $DEBIAN_IMAGE_NAME is missing from $DEBIAN_BASE_URL/SHA512SUMS" >&2; exit 1; }

fingerprint="$({
  printf '%s\n' "$GUEST_ARCH" "$DEBIAN_BASE_URL" "$DEBIAN_IMAGE_NAME" "$expected_sha512"
  find "${INPUTS[@]}" -type f | LC_ALL=C sort | while IFS= read -r input; do
    printf '%s\0' "${input#$ROOT/}"
    cat "$input"
    printf '\0'
  done
} | shasum -a 256 | awk '{print $1}')"

provision_key="$("$SCRIPT_DIR/provision-key.sh" "$GUEST_ARCH" "$expected_sha512")"

outputs_ready=1
for output in "${OUTPUTS[@]}"; do
  if [ ! -s "$output" ]; then
    outputs_ready=0
    break
  fi
done

if [ "$outputs_ready" -eq 1 ] && [ -f "$STAMP" ] && [ "$(cat "$STAMP")" = "$fingerprint" ]; then
  printf '\n== guest runtime is up to date ==\n'
  exit 0
fi

command -v docker >/dev/null 2>&1 || { echo "error: Docker is required to build the guest runtime" >&2; exit 1; }
docker info >/dev/null 2>&1 || { echo "error: Docker is not running" >&2; exit 1; }

# From here on a failed or interrupted build must not leave the previous
# fingerprint claiming that the outputs are current.
rm -f "$STAMP"

actual_sha512=""
if [ -f "$SOURCE_IMAGE" ]; then
  actual_sha512="$(shasum -a 512 "$SOURCE_IMAGE" | awk '{print $1}')"
fi

if [ "$actual_sha512" != "$expected_sha512" ]; then
  printf '\n== download Debian nocloud %s image ==\n' "$GUEST_ARCH"
  rm -f "$SOURCE_IMAGE"
  curl --fail --location --retry 3 --retry-delay 2 \
    --output "$image_partial" \
    "$DEBIAN_BASE_URL/$DEBIAN_IMAGE_NAME"

  actual_sha512="$(shasum -a 512 "$image_partial" | awk '{print $1}')"
  [ "$actual_sha512" = "$expected_sha512" ] || {
    echo "error: SHA512 mismatch for $DEBIAN_IMAGE_NAME" >&2
    exit 1
  }
  mv "$image_partial" "$SOURCE_IMAGE"
else
  printf '\n== use cached Debian image ==\n'
fi

printf '\n== build guest image builder ==\n'
DOCKER_BUILDKIT=1 docker build \
  --platform "linux/$GUEST_ARCH" \
  --tag "$BUILDER_IMAGE" \
  --file "$SCRIPT_DIR/Dockerfile" \
  "$ROOT"

if [ ! -s "$BASE_CACHE/base.qcow2" ] || [ ! -s "$BASE_CACHE/Image" ] || [ ! -s "$BASE_CACHE/initrd" ] \
    || [ ! -f "$BASE_KEY_FILE" ] || [ "$(cat "$BASE_KEY_FILE")" != "$provision_key" ]; then
  printf '\n== build guest base ==\n'
  rm -rf "$BASE_CACHE"
  mkdir -p "$BASE_CACHE"
  docker run --rm \
    --platform "linux/$GUEST_ARCH" \
    --privileged \
    --entrypoint /usr/local/bin/build-varmint-base \
    --volume "$CACHE_DIR:/input:ro" \
    --volume "$BASE_CACHE:/output" \
    "$BUILDER_IMAGE" "/input/$DEBIAN_IMAGE_NAME"
  printf '%s\n' "$provision_key" > "$BASE_KEY_FILE"
else
  printf '\n== reuse guest base ==\n'
fi

printf '\n== assemble guest image ==\n'
docker run --rm \
  --platform "linux/$GUEST_ARCH" \
  --entrypoint /usr/local/bin/build-varmint-image \
  --volume "$BASE_CACHE:/base:ro" \
  --volume "$OUTPUT_DIR:/output" \
  --env "HOST_UID=$(id -u)" \
  --env "HOST_GID=$(id -g)" \
  --env "SOURCE_URL=$DEBIAN_BASE_URL/$DEBIAN_IMAGE_NAME" \
  --env "SOURCE_SHA512=$expected_sha512" \
  --env "ZSTD_LEVEL=${ZSTD_LEVEL:-15}" \
  "$BUILDER_IMAGE"

printf '%s\n' "$fingerprint" > "$STAMP"
printf '\nGuest runtime ready in %s\n' "$OUTPUT_DIR"
