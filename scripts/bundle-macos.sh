#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
if [ "$(uname -m)" != arm64 ]; then
  printf '%s\n' "Для сборки Эфира с ZONOS3-Mini нужен Mac с Apple Silicon." >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET=14.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$PWD/target"}"
bash scripts/build-zonos-macos.sh
# The optimized Apple Silicon binaries ship in a ZIP-format wheel. Only
# the two native libraries are needed, including on a machine without Python.
runtime="$CARGO_TARGET_DIR/sherpa-native/1.12.40-arm64"
mkdir -p "$runtime"
if ! (cd "$runtime" && shasum -a 256 -c --status checksums.sha256 2>/dev/null); then
  files="$(mktemp -d "$runtime/.download.XXXXXX")"
  trap 'rm -rf "$files"' EXIT
  archive="$files/sherpa-onnx-core.whl"
  curl --fail --silent --show-error --location --retry 2 \
    "https://files.pythonhosted.org/packages/b0/be/87b7deedec6a94688b2090c53646a42045984836e0f358be693f48c7d11d/sherpa_onnx_core-1.12.40-py3-none-macosx_11_0_arm64.whl" \
    -o "$archive"
  printf '%s  %s\n' 6bb87aa47e866c64f741a211e03c4d8c57a11648503dbedfe59b689d2ad2b06f "$archive" | shasum -a 256 -c --status
  for lib in libsherpa-onnx-c-api.dylib libonnxruntime.1.24.4.dylib; do
    unzip -p "$archive" "sherpa_onnx/lib/$lib" > "$files/$lib"
    mv "$files/$lib" "$runtime/"
  done
  (cd "$runtime" && shasum -a 256 libsherpa-onnx-c-api.dylib libonnxruntime.1.24.4.dylib > checksums.sha256)
  rm -rf "$files"
  trap - EXIT
fi
ln -sfn libonnxruntime.1.24.4.dylib "$runtime/libonnxruntime.dylib"
export SHERPA_ONNX_LIB_DIR="$runtime"
cargo build --release --locked

output="$CARGO_TARGET_DIR/release/bundle/macos"
mkdir -p "$output"
staging="$(mktemp -d "$output/.efir.XXXXXX")"
trap 'rm -rf "$staging"' EXIT

app="$staging/Эфир.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$CARGO_TARGET_DIR/release/efir-voice" "$contents/MacOS/"
zonos="$CARGO_TARGET_DIR/zonos-native"
mkdir -p "$contents/Frameworks"
for lib in libsherpa-onnx-c-api.dylib libonnxruntime.1.24.4.dylib; do
  install -m 755 "$SHERPA_ONNX_LIB_DIR/$lib" "$contents/Frameworks/"
  codesign --force --sign - "$contents/Frameworks/$lib"
done
install -m 755 "$zonos/zonos3-server" "$contents/MacOS/"
mkdir -p "$contents/Resources/licenses/zonos"
install -m 644 "$zonos"/licenses/* "$contents/Resources/licenses/zonos/"
codesign --force --sign - "$contents/MacOS/zonos3-server"
install -m 644 packaging/macos/Info.plist "$contents/"
install -m 644 packaging/macos/AppIcon.icns "$contents/Resources/"
install -m 644 assets/GolosText-OFL.txt "$contents/Resources/"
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
