#!/usr/bin/env bash
set -euo pipefail

# Build and assemble Broom.app into build/Broom.app.
#
# Usage:
#   ./scripts/bundle.sh                          # release build (default)
#   ./scripts/bundle.sh --debug                  # fast debug build
#   ./scripts/bundle.sh --bin-dir build/universal # package pre-built binaries (e.g. universal lipo output)
#   SIGN_IDENTITY="Developer ID Application: ..." ./scripts/bundle.sh

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PROFILE="release"
CARGO_FLAG="--release"
BIN_DIR=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --debug)
      PROFILE="debug"
      CARGO_FLAG=""
      shift
      ;;
    --release)
      PROFILE="release"
      CARGO_FLAG="--release"
      shift
      ;;
    --bin-dir)
      if [[ $# -lt 2 ]]; then
        echo "Missing argument for --bin-dir" >&2
        exit 1
      fi
      BIN_DIR="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--release | --debug] [--bin-dir <dir>]"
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

if [[ -z "$BIN_DIR" ]]; then
  echo "==> Building Broom v${VERSION} (${PROFILE})..."
  cargo build $CARGO_FLAG -p broom-app -p broom -p broom-helper
  BIN_DIR="$ROOT_DIR/target/$PROFILE"
else
  echo "==> Packaging pre-built Broom v${VERSION} binaries from ${BIN_DIR}..."
fi

for bin in broom-app broom broom-helper; do
  if [[ ! -f "$BIN_DIR/$bin" ]]; then
    echo "Missing binary: $BIN_DIR/$bin" >&2
    exit 1
  fi
done

OUT_DIR="$ROOT_DIR/build"
APP_BUNDLE="$OUT_DIR/Broom.app"
CONTENTS="$APP_BUNDLE/Contents"

echo "==> Assembling ${APP_BUNDLE}..."
rm -rf "$APP_BUNDLE"
mkdir -p \
  "$CONTENTS/MacOS" \
  "$CONTENTS/Helpers" \
  "$CONTENTS/Library/LaunchDaemons" \
  "$CONTENTS/Resources"

# Executables & launchd plist
cp "$BIN_DIR/broom-app" "$CONTENTS/MacOS/Broom"
cp "$BIN_DIR/broom-helper" "$CONTENTS/MacOS/com.broom.Broom.helper"
cp "$BIN_DIR/broom" "$CONTENTS/Helpers/broom"
cp "$ROOT_DIR/crates/helper/com.broom.Broom.helper.plist" \
  "$CONTENTS/Library/LaunchDaemons/com.broom.Broom.helper.plist"
chmod +x \
  "$CONTENTS/MacOS/Broom" \
  "$CONTENTS/MacOS/com.broom.Broom.helper" \
  "$CONTENTS/Helpers/broom"

# Info.plist & PkgInfo
cp "$ROOT_DIR/crates/broom-app/Info.plist" "$CONTENTS/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$CONTENTS/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $VERSION" "$CONTENTS/Info.plist"
printf 'APPL????' > "$CONTENTS/PkgInfo"
plutil -lint "$CONTENTS/Info.plist" >/dev/null

# Generate AppIcon.icns from assets/icon.png
ICON_SRC="$ROOT_DIR/assets/icon.png"
if [[ -f "$ICON_SRC" ]]; then
  ICONSET="$OUT_DIR/AppIcon.iconset"
  rm -rf "$ICONSET"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$CONTENTS/Resources/AppIcon.icns"
  rm -rf "$ICONSET"
fi

# Code signing (Developer ID if SIGN_IDENTITY is provided, otherwise ad-hoc)
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
SIGN_ARGS=(--force --sign "$SIGN_IDENTITY")
if [[ "$SIGN_IDENTITY" != "-" ]]; then
  SIGN_ARGS+=(--options runtime --timestamp)
fi

echo "==> Signing (${SIGN_IDENTITY})..."
codesign "${SIGN_ARGS[@]}" "$CONTENTS/Helpers/broom"
codesign "${SIGN_ARGS[@]}" "$CONTENTS/MacOS/com.broom.Broom.helper"
codesign "${SIGN_ARGS[@]}" "$APP_BUNDLE"

echo "==> Verifying bundle..."
codesign --verify --deep --strict "$APP_BUNDLE"

echo "==> Done: ${APP_BUNDLE}"
echo "    Launch: open \"${APP_BUNDLE}\""
echo "    Demo:   open -n \"${APP_BUNDLE}\" --args --demo"
