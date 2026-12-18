#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
work="${CARGO_TARGET_DIR:-"$PWD/target"}/zonos-native"
mkdir -p "$work"
work="$(cd "$work" && pwd)"

unpack() {
  local repo="$1" revision="$2" dest="$3" staging
  # Stage an entire checkout before publishing it so interrupted downloads
  # can be retried on the next build.
  if [ -f "$dest/.efir-source-$revision" ]; then
    return
  fi
  staging="$(mktemp -d "$work/.source.XXXXXX")"
  if ! curl --fail --silent --show-error --location --retry 2 \
    "https://codeload.github.com/$repo/tar.gz/$revision" |
    tar -xz --strip-components=1 -C "$staging"; then
    rm -rf "$staging"
    return 1
  fi
  touch "$staging/.efir-source-$revision"
  mkdir -p "$(dirname "$dest")"
  if [ -d "$dest" ]; then
    rmdir "$dest"
  fi
  mv "$staging" "$dest"
}

revision=77a3bafdeb2eb2b99d1c15d2bf3339b6062bfc74
src="$work/$revision"
unpack Zyphra/ZONOS3-Mini "$revision" "$src"
unpack ggml-org/ggml a05c9922613c6a2230dbb1d0de679519ecafb4f0 "$src/servers/ggml/ggml"
unpack Zyphra/zyphra-textnorm bc3157c0e213bed7ee608c36c4e102f76994383b "$src/third_party/zyphra-textnorm"
# Upstream CMake applies its patches from this directory. Give it a Git
# root of its own when the build directory sits inside the Éfir checkout.
if [ ! -d "$src/servers/ggml/ggml/.git" ]; then
  git -C "$src/servers/ggml/ggml" init --quiet
fi
patch="$PWD/scripts/zonos-macos-wav.patch"
if ! (cd "$src/servers/ggml" && patch --dry-run -f -R -p1 < "$patch") >/dev/null 2>&1; then
  (cd "$src/servers/ggml" && patch -f -p1 < "$patch")
fi
patch="$PWD/scripts/zonos-parent-lifetime.patch"
if ! (cd "$src/servers/ggml" && patch --dry-run -f -R -p1 < "$patch") >/dev/null 2>&1; then
  (cd "$src/servers/ggml" && patch -f -p1 < "$patch")
fi

# Only the Rust text normalizer uses this Cargo profile. Build it in parallel
# without fat LTO. GGML and its Metal kernels still use CMake's Release flags.
export CARGO_PROFILE_RELEASE_LTO=off
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
export CARGO_PROFILE_RELEASE_OPT_LEVEL=1
cmake -S "$src/servers/ggml" -B "$work/build" \
  -DCMAKE_BUILD_TYPE=Release -DCMAKE_OSX_ARCHITECTURES=arm64 \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 -DBUILD_SHARED_LIBS=OFF \
  -DBUILD_TESTING=OFF -DGGML_NATIVE=OFF -DGGML_METAL=ON
cmake --build "$work/build" --target zonos3-server --parallel "${ZONOS_BUILD_JOBS:-6}"
install -m 755 "$work/build/zonos3-server" "$work/zonos3-server"

mkdir -p "$work/licenses"
install -m 644 "$src/LICENSE" "$work/licenses/ZONOS3-Mini-LICENSE"
install -m 644 "$src/NOTICE" "$work/licenses/ZONOS3-Mini-NOTICE"
install -m 644 "$src/servers/ggml/ggml/LICENSE" "$work/licenses/ggml-LICENSE"
install -m 644 "$src/third_party/zyphra-textnorm/LICENSE" "$work/licenses/zyphra-textnorm-LICENSE"
install -m 644 "$src/third_party/zyphra-textnorm/NOTICE" "$work/licenses/zyphra-textnorm-NOTICE"
install -m 644 "$src"/third_party/licenses/*.txt "$work/licenses/"
