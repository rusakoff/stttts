#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=12.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$PWD/target"}"
cargo build --release --locked

output="$CARGO_TARGET_DIR/release/bundle/macos"
mkdir -p "$output"
staging="$(mktemp -d "$output/.efir.XXXXXX")"
trap 'rm -rf "$staging"' EXIT

app="$staging/Эфир.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources/speech"
install -m 755 "$CARGO_TARGET_DIR/release/efir-voice" "$contents/MacOS/"
install -m 644 packaging/macos/Info.plist "$contents/"
install -m 644 packaging/macos/AppIcon.icns "$contents/Resources/"
install -m 644 speech/{engine.py,openvoice.py,requirements-openvoice.txt,local_voices.py,models.json,loudness.py,silero_text.py,requirements.txt,requirements-silero.txt,requirements-kokoro.txt,requirements-kokoro-ru.txt,requirements-qwen.txt,requirements-qwen-ru.txt} "$contents/Resources/speech/"
mkdir -p "$contents/Resources/speech/presets"
install -m 644 speech/presets/*.{wav,txt} "$contents/Resources/speech/presets/"
codesign --force --sign - --entitlements packaging/macos/Entitlements.plist "$app"
codesign --verify --deep --strict "$app"

destination="$output/Эфир.app"
if [ -e "$destination" ]; then
  mv "$destination" "$staging/previous.app"
fi
if ! mv "$app" "$destination"; then
  if [ -e "$staging/previous.app" ]; then
    mv "$staging/previous.app" "$destination"
  fi
  exit 1
fi
printf '%s\n' "$destination"
