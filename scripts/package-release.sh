#!/usr/bin/env bash
set -euo pipefail

# Package macOS release artifacts into build/release/:
#   - Broom-<version>.dmg          (signed/notarized disk image with Broom.app + /Applications link)
#   - Broom-<version>.zip          (zip of Broom.app, consumed by in-app updater)
#   - broom-<version>-macos.zip    (standalone broom CLI binary)
#   - SHA256SUMS                   (SHA-256 checksums for all three archives)
#
# Usage:
#   ./scripts/package-release.sh [--bin-dir <dir>] [--out-dir <dir>]
#
# Optional environment variables:
#   SIGN_IDENTITY           Developer ID Application identity (default: "-" ad-hoc)
#   APPLE_NOTARY_KEY_PATH   Path to App Store Connect API .p8 private key
#   APPLE_NOTARY_KEY_ID     App Store Connect API Key ID
#   APPLE_NOTARY_ISSUER_ID  App Store Connect API Issuer ID
#   NOTARY_PROFILE          Alternative notarytool keychain profile name

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BIN_DIR=""
OUT_DIR="$ROOT_DIR/build/release"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      if [[ $# -lt 2 ]]; then
        echo "Missing argument for --bin-dir" >&2
        exit 1
      fi
      BIN_DIR="$2"
      shift 2
      ;;
    --out-dir)
      if [[ $# -lt 2 ]]; then
        echo "Missing argument for --out-dir" >&2
        exit 1
      fi
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--bin-dir <dir>] [--out-dir <dir>]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' Cargo.toml)"
if [[ -z "$VERSION" ]]; then
  echo "Failed to read workspace version from Cargo.toml" >&2
  exit 1
fi

SIGN_IDENTITY="${SIGN_IDENTITY:--}"
NOTARIZE="false"
NOTARY_ARGS=()
if [[ "$SIGN_IDENTITY" != "-" ]]; then
  if [[ -n "${APPLE_NOTARY_KEY_PATH:-}" && -n "${APPLE_NOTARY_KEY_ID:-}" && -n "${APPLE_NOTARY_ISSUER_ID:-}" ]]; then
    NOTARIZE="true"
    NOTARY_ARGS=(
      --key "$APPLE_NOTARY_KEY_PATH"
      --key-id "$APPLE_NOTARY_KEY_ID"
      --issuer "$APPLE_NOTARY_ISSUER_ID"
    )
  elif [[ -n "${NOTARY_PROFILE:-}" ]]; then
    NOTARIZE="true"
    NOTARY_ARGS=(--keychain-profile "$NOTARY_PROFILE")
  fi
fi

# 1. Assemble & sign Broom.app
BUNDLE_ARGS=()
if [[ -n "$BIN_DIR" ]]; then
  BUNDLE_ARGS+=(--bin-dir "$BIN_DIR")
else
  BUNDLE_ARGS+=(--release)
fi
SIGN_IDENTITY="$SIGN_IDENTITY" "$ROOT_DIR/scripts/bundle.sh" "${BUNDLE_ARGS[@]}"

APP_BUNDLE="$ROOT_DIR/build/Broom.app"
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

APP_ZIP_NAME="Broom-${VERSION}.zip"
DMG_NAME="Broom-${VERSION}.dmg"
CLI_ZIP_NAME="broom-${VERSION}-macos.zip"

APP_ZIP_PATH="$OUT_DIR/$APP_ZIP_NAME"
DMG_PATH="$OUT_DIR/$DMG_NAME"
CLI_ZIP_PATH="$OUT_DIR/$CLI_ZIP_NAME"

# 2. Zip Broom.app (and notarize + staple + re-zip when credentials are provided)
echo "==> Creating ${APP_ZIP_NAME}..."
ditto -c -k --sequesterRsrc --keepParent "$APP_BUNDLE" "$APP_ZIP_PATH"

if [[ "$NOTARIZE" == "true" ]]; then
  echo "==> Submitting ${APP_ZIP_NAME} for Apple notarization..."
  xcrun notarytool submit "$APP_ZIP_PATH" "${NOTARY_ARGS[@]}" --wait
  echo "==> Stapling ${APP_BUNDLE}..."
  xcrun stapler staple "$APP_BUNDLE"
  xcrun stapler validate "$APP_BUNDLE"
  spctl --assess --type execute --verbose=4 "$APP_BUNDLE"
  rm -f "$APP_ZIP_PATH"
  echo "==> Re-packing stapled ${APP_ZIP_NAME}..."
  ditto -c -k --sequesterRsrc --keepParent "$APP_BUNDLE" "$APP_ZIP_PATH"
fi

# 3. Create compressed DMG with Broom.app + /Applications symlink
echo "==> Creating ${DMG_NAME}..."
DMG_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/broom-dmg.XXXXXX")"
trap 'rm -rf "$DMG_STAGE"' EXIT
cp -R "$APP_BUNDLE" "$DMG_STAGE/Broom.app"
ln -s /Applications "$DMG_STAGE/Applications"

hdiutil create \
  -volname "Broom" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$DMG_PATH" >/dev/null

if [[ "$SIGN_IDENTITY" != "-" ]]; then
  echo "==> Signing ${DMG_NAME}..."
  codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG_PATH"
fi

if [[ "$NOTARIZE" == "true" ]]; then
  echo "==> Submitting ${DMG_NAME} for Apple notarization..."
  xcrun notarytool submit "$DMG_PATH" "${NOTARY_ARGS[@]}" --wait
  echo "==> Stapling ${DMG_NAME}..."
  xcrun stapler staple "$DMG_PATH"
  xcrun stapler validate "$DMG_PATH"
fi

# 4. Package standalone CLI zip
echo "==> Creating ${CLI_ZIP_NAME}..."
CLI_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/broom-cli.XXXXXX")"
cp "$APP_BUNDLE/Contents/Helpers/broom" "$CLI_STAGE/broom"
chmod +x "$CLI_STAGE/broom"
ditto -c -k --sequesterRsrc "$CLI_STAGE" "$CLI_ZIP_PATH"
rm -rf "$CLI_STAGE"

# 5. Generate SHA256SUMS (format expected by disk_core::update::checksum)
echo "==> Generating SHA256SUMS..."
(
  cd "$OUT_DIR"
  shasum -a 256 "$DMG_NAME" "$APP_ZIP_NAME" "$CLI_ZIP_NAME" > SHA256SUMS
)

echo "==> Release artifacts ready in ${OUT_DIR}:"
cat "$OUT_DIR/SHA256SUMS"
