#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SDK_DIR="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
NDK_CC="${ANDROID_NDK_CC:-$SDK_DIR/ndk/27.0.12077973/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android29-clang}"
NDK_AR="${ANDROID_NDK_AR:-$SDK_DIR/ndk/27.0.12077973/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-ar}"

if [ ! -x "$NDK_CC" ]; then
  echo "[nexus-6p/build] ERROR: missing NDK compiler: $NDK_CC" >&2
  exit 1
fi

mkdir -p "$ROOT_DIR/build"
echo "[nexus-6p/build] compiling mayphus-nexus6p (aarch64-linux-android, release)..."
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_CC" \
CC_aarch64_linux_android="$NDK_CC" \
AR_aarch64_linux_android="$NDK_AR" \
cargo build --manifest-path "$ROOT_DIR/Cargo.toml" --target aarch64-linux-android --release

cp -f "$ROOT_DIR/target/aarch64-linux-android/release/mayphus-nexus6p" "$ROOT_DIR/build/mayphus-nexus6p"
chmod 755 "$ROOT_DIR/build/mayphus-nexus6p"
echo "[nexus-6p/build] built $ROOT_DIR/build/mayphus-nexus6p"
