#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if command -v podman >/dev/null 2>&1; then
  ENGINE=podman
elif command -v docker >/dev/null 2>&1; then
  ENGINE=docker
else
  echo "error: neither podman nor docker found in PATH" >&2
  exit 1
fi

RUST_VERSION="$(sed -nE 's/^channel[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' rust-toolchain.toml | head -n1)"
if [[ -z "$RUST_VERSION" ]]; then
  echo "error: failed to parse toolchain channel from rust-toolchain.toml" >&2
  exit 1
fi

IMAGE_TAG="voxa-portable-export"
DIST_DIR="$ROOT_DIR/dist"

"$ENGINE" build \
  --layers \
  --ignorefile deploy/portable.containerignore \
  --build-arg "RUST_VERSION=${RUST_VERSION}" \
  -f deploy/Containerfile.portable \
  -t "$IMAGE_TAG" \
  "$@" \
  .

mkdir -p "$DIST_DIR"
cid="$("$ENGINE" create "$IMAGE_TAG")"
trap '"$ENGINE" rm -f "$cid" >/dev/null 2>&1 || true' EXIT

"$ENGINE" cp "$cid:/out/." "$DIST_DIR/"

archive="$DIST_DIR/voxa-linux-x86_64.tar.gz"
sha_file="$archive.sha256"
echo "Artifact: $archive ($(du -h "$archive" | cut -f1))"
echo "SHA256:   $(cat "$sha_file")"
