#!/usr/bin/env bash
set -euo pipefail

# Render Homebrew Cask (Casks/broom.rb) and Formula (Formula/broom.rb) from templates.
#
# Usage:
#   ./scripts/render-homebrew.sh \
#     --version 0.0.1 \
#     --checksums build/release/SHA256SUMS \
#     --out-dir build/homebrew
#
# Or pass hashes directly:
#   ./scripts/render-homebrew.sh \
#     --version 0.0.1 \
#     --dmg-sha256 <64-hex> \
#     --cli-sha256 <64-hex> \
#     --out-dir build/homebrew

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

VERSION=""
CHECKSUMS_FILE=""
DMG_SHA256=""
CLI_SHA256=""
OUT_DIR="$ROOT_DIR/build/homebrew"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="$2"
      shift 2
      ;;
    --checksums)
      CHECKSUMS_FILE="$2"
      shift 2
      ;;
    --dmg-sha256)
      DMG_SHA256="$2"
      shift 2
      ;;
    --cli-sha256)
      CLI_SHA256="$2"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 --version <ver> (--checksums <SHA256SUMS> | --dmg-sha256 <hex> --cli-sha256 <hex>) [--out-dir <dir>]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="${VERSION#v}"
if [[ -z "$VERSION" ]]; then
  VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' "$ROOT_DIR/Cargo.toml")"
fi

if [[ -n "$CHECKSUMS_FILE" ]]; then
  if [[ ! -f "$CHECKSUMS_FILE" ]]; then
    echo "Checksums file not found: $CHECKSUMS_FILE" >&2
    exit 1
  fi
  DMG_NAME="Broom-${VERSION}.dmg"
  CLI_NAME="broom-${VERSION}-macos.zip"
  DMG_SHA256="$(awk -v f="$DMG_NAME" '$2 == f || $2 == "*"f { print tolower($1); exit }' "$CHECKSUMS_FILE")"
  CLI_SHA256="$(awk -v f="$CLI_NAME" '$2 == f || $2 == "*"f { print tolower($1); exit }' "$CHECKSUMS_FILE")"
fi

if [[ ! "$DMG_SHA256" =~ ^[0-9a-f]{64}$ ]]; then
  echo "Invalid or missing DMG SHA-256: '${DMG_SHA256}'" >&2
  exit 1
fi
if [[ ! "$CLI_SHA256" =~ ^[0-9a-f]{64}$ ]]; then
  echo "Invalid or missing CLI zip SHA-256: '${CLI_SHA256}'" >&2
  exit 1
fi

mkdir -p "$OUT_DIR/Casks" "$OUT_DIR/Formula"

render() {
  local src="$1"
  local dst="$2"
  sed \
    -e "s/{{VERSION}}/${VERSION}/g" \
    -e "s/{{DMG_SHA256}}/${DMG_SHA256}/g" \
    -e "s/{{CLI_ZIP_SHA256}}/${CLI_SHA256}/g" \
    "$src" > "$dst"
}

render \
  "$ROOT_DIR/packaging/homebrew/Casks/broom.rb.tmpl" \
  "$OUT_DIR/Casks/broom.rb"
render \
  "$ROOT_DIR/packaging/homebrew/Formula/broom.rb.tmpl" \
  "$OUT_DIR/Formula/broom.rb"

if command -v ruby >/dev/null 2>&1; then
  ruby -c "$OUT_DIR/Casks/broom.rb" >/dev/null
  ruby -c "$OUT_DIR/Formula/broom.rb" >/dev/null
fi

echo "==> Rendered Homebrew tap files in ${OUT_DIR}:"
echo "    - ${OUT_DIR}/Casks/broom.rb"
echo "    - ${OUT_DIR}/Formula/broom.rb"
