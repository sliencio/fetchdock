#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"

if [[ "$(uname -s)" != Darwin ]]; then
  echo 'Run this script on macOS.' >&2
  exit 1
fi

if [[ $# -gt 1 || "${1:-native}" != native && "${1:-native}" != universal ]]; then
  echo 'Usage: scripts/package-mac.sh [native|universal]' >&2
  exit 2
fi

export CARGO_TARGET_DIR="$ROOT/.build/macos"
OUTPUT="$ROOT/package/macos"
TARGET_ARGS=()
BUNDLE_DIR="$CARGO_TARGET_DIR/release/bundle"
ARCH="$(uname -m)"
if [[ "${1:-native}" == universal ]]; then
  TARGET_ARGS=(--target universal-apple-darwin)
  BUNDLE_DIR="$CARGO_TARGET_DIR/universal-apple-darwin/release/bundle"
  ARCH=universal
fi

# Only clear the output and the Tauri bundle directories owned by this script.
for directory in "$ROOT/package" "$ROOT/.build" "$CARGO_TARGET_DIR" \
  "$CARGO_TARGET_DIR/release" "$CARGO_TARGET_DIR/universal-apple-darwin" \
  "$CARGO_TARGET_DIR/universal-apple-darwin/release"; do
  if [[ -L "$directory" ]]; then
    echo "Packaging directory is a symbolic link: $directory" >&2
    exit 1
  fi
done
rm -rf -- "$OUTPUT" "$CARGO_TARGET_DIR/release/bundle" "$CARGO_TARGET_DIR/universal-apple-darwin/release/bundle"
mkdir -p "$OUTPUT"

if [[ "$ARCH" == universal ]]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
fi
npm ci
BUILD_ARGS=(--bundles app)
if [[ "${1:-native}" == universal ]]; then
  BUILD_ARGS+=("${TARGET_ARGS[@]}")
fi
npm run tauri -- build "${BUILD_ARGS[@]}"

APP_NAME="$(node -p 'require("./src-tauri/tauri.conf.json").productName')"
APP="$BUNDLE_DIR/macos/$APP_NAME.app"
if [[ ! -d "$APP" ]]; then
  echo "Missing bundle: $APP" >&2
  exit 1
fi
if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  codesign --force --sign - "$APP"
fi
ditto "$APP" "$OUTPUT/$APP_NAME.app"

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/release-downloader-dmg.XXXXXX")"
trap 'rm -rf -- "$STAGE"' EXIT
mkdir "$STAGE/contents"
ditto "$APP" "$STAGE/contents/$APP_NAME.app"
ln -s /Applications "$STAGE/contents/Applications"
VERSION="$(node -p 'require("./src-tauri/tauri.conf.json").version')"
hdiutil makehybrid -quiet -hfs -hfs-volume-name "$APP_NAME" \
  -o "$STAGE/installer" "$STAGE/contents"
hdiutil convert -quiet "$STAGE/installer.dmg" -format UDZO \
  -o "$OUTPUT/${APP_NAME}_${VERSION}_${ARCH}.dmg"
if [[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]]; then
  archive="$OUTPUT/$APP_NAME.app.tar.gz"
  # Archive the same signed application that the DMG contains.
  COPYFILE_DISABLE=1 tar -czf "$archive" -C "$OUTPUT" "$APP_NAME.app"
  npm run tauri -- signer sign --app-version "$VERSION" "$archive"
fi
printf 'Packages: %s\n' "$OUTPUT"
