#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FLAVOR="${FLAVOR:-appliance}"
SDK_DIR="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
BUILD_TOOLS="${ANDROID_BUILD_TOOLS:-$SDK_DIR/build-tools/35.0.0}"
PLATFORM_JAR="${ANDROID_PLATFORM_JAR:-$SDK_DIR/platforms/android-35/android.jar}"
NDK_CC="${ANDROID_NDK_CC:-$SDK_DIR/ndk/27.0.12077973/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android35-clang}"
NDK_AR="${ANDROID_NDK_AR:-$SDK_DIR/ndk/27.0.12077973/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-ar}"
RUST_DIR="$ROOT_DIR/../.."
RUST_SO="$RUST_DIR/target/aarch64-linux-android/release/libmayphus_android.so"

BUILD_DIR="$ROOT_DIR/build"
COMMON_DIR="$ROOT_DIR/common"
KEYSTORE="$BUILD_DIR/debug.keystore"

case "$FLAVOR" in
  appliance) FLAVORS=("appliance") ;;
  phone)     FLAVORS=("phone") ;;
  tv)        FLAVORS=("tv") ;;
  all)       FLAVORS=("appliance" "phone" "tv") ;;
  *)
    echo "[android/build] ERROR: unknown FLAVOR='$FLAVOR' (expected: appliance | phone | tv | all)" >&2
    exit 1
    ;;
esac

mkdir -p "$BUILD_DIR"

for tool in "$BUILD_TOOLS/aapt2" "$BUILD_TOOLS/d8" "$BUILD_TOOLS/zipalign" "$BUILD_TOOLS/apksigner" "$PLATFORM_JAR" "$NDK_CC"; do
  if [ ! -e "$tool" ]; then
    echo "[android/build] ERROR: missing toolchain file: $tool" >&2
    exit 1
  fi
done

build_rust_so() {
  local flavor="$1"
  local cargo_args=(-p mayphus-android --target aarch64-linux-android --release)
  if [ "$flavor" = "appliance" ]; then
    cargo_args+=(--features vision)
  fi
  echo "[android/build][$flavor] compiling Rust libmayphus_android.so (arm64-v8a)..."
  (cd "$RUST_DIR" && \
    CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_CC" \
    CC_aarch64_linux_android="$NDK_CC" \
    AR_aarch64_linux_android="$NDK_AR" \
    cargo build "${cargo_args[@]}")
}

if [ ! -f "$KEYSTORE" ]; then
  keytool -genkeypair -v \
    -keystore "$KEYSTORE" \
    -alias mayphus \
    -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass mayphus -keypass mayphus \
    -dname "CN=Mayphus,O=Mayphus,C=CN" >/dev/null 2>&1
fi

build_apk() {
  local flavor="$1"
  local flavor_dir="$ROOT_DIR/flavors/$flavor"
  local work_dir="$BUILD_DIR/work/$flavor"
  local res_dir="$work_dir/res"
  local raw_stage="$work_dir/raw_stage"
  local gen_dir="$work_dir/gen"
  local obj_dir="$work_dir/obj"
  local dex_dir="$work_dir/dex"
  local out_apk="$BUILD_DIR/mayphus-${flavor}.apk"

  if [ ! -f "$flavor_dir/AndroidManifest.xml" ]; then
    echo "[android/build] ERROR: missing manifest for flavor '$flavor': $flavor_dir/AndroidManifest.xml" >&2
    exit 1
  fi

  build_rust_so "$flavor"

  if [ "$flavor" = "appliance" ]; then
    echo "[android/build] compiling native mayphus-hw..."
    "$NDK_CC" -O2 -Wall -Wextra -pthread -lm \
      "$flavor_dir/native/mayphus-hw.c" \
      "$flavor_dir/native/call_audio.c" \
      -o "$BUILD_DIR/mayphus-hw"
  fi

  echo "[android/build][$flavor] compiling resources with aapt2..."
  rm -rf "$work_dir"
  mkdir -p "$res_dir" "$raw_stage/raw" "$gen_dir" "$obj_dir" "$dex_dir"
  cp "$RUST_DIR/stage/assets/display_ui.html" "$raw_stage/raw/display.html"

  local res_zips=()
  "$BUILD_TOOLS/aapt2" compile --dir "$COMMON_DIR/res" -o "$res_dir/common.zip"
  res_zips+=("$res_dir/common.zip")

  "$BUILD_TOOLS/aapt2" compile --dir "$raw_stage" -o "$res_dir/raw.zip"
  res_zips+=("$res_dir/raw.zip")

  if [ -d "$flavor_dir/res" ]; then
    "$BUILD_TOOLS/aapt2" compile --dir "$flavor_dir/res" -o "$res_dir/flavor.zip"
    res_zips+=("$res_dir/flavor.zip")
  fi

  "$BUILD_TOOLS/aapt2" link \
    -o "$work_dir/unaligned.apk" \
    -I "$PLATFORM_JAR" \
    --manifest "$flavor_dir/AndroidManifest.xml" \
    --java "$gen_dir" \
    --min-sdk-version 28 \
    --target-sdk-version 35 \
    "${res_zips[@]}"

  echo "[android/build][$flavor] compiling Java sources..."
  local srcs=()
  while IFS= read -r -d '' f; do
    srcs+=("$f")
  done < <(find "$COMMON_DIR/src" "$flavor_dir/src" "$gen_dir" -name '*.java' -print0)

  javac --release 17 -cp "$PLATFORM_JAR" -d "$obj_dir" "${srcs[@]}"

  echo "[android/build][$flavor] dexing with d8..."
  local cls=()
  while IFS= read -r -d '' f; do
    cls+=("$f")
  done < <(find "$obj_dir" -name '*.class' -print0)

  "$BUILD_TOOLS/d8" --min-api 28 --lib "$PLATFORM_JAR" --output "$dex_dir" "${cls[@]}"

  echo "[android/build][$flavor] packaging & signing APK..."
  python3 - "$work_dir/unaligned.apk" "$dex_dir/classes.dex" "$RUST_SO" "$work_dir/with-dex.apk" <<'PY'
import shutil
import sys
import zipfile

src_apk, dex_path, so_path, out_apk = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
shutil.copyfile(src_apk, out_apk)
with zipfile.ZipFile(out_apk, "a", compression=zipfile.ZIP_DEFLATED) as zf:
    zf.write(dex_path, "classes.dex")
    zf.write(so_path, "lib/arm64-v8a/libmayphus_android.so")
PY

  "$BUILD_TOOLS/zipalign" -f 4 "$work_dir/with-dex.apk" "$work_dir/aligned.apk"

  "$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-key-alias mayphus \
    --ks-pass pass:mayphus \
    --key-pass pass:mayphus \
    --out "$out_apk" \
    "$work_dir/aligned.apk"

  "$BUILD_TOOLS/apksigner" verify "$out_apk"
  rm -f "$work_dir/unaligned.apk" "$work_dir/with-dex.apk" "$work_dir/aligned.apk" "${out_apk}.idsig"

  if [ "$flavor" = "appliance" ]; then
    cp -f "$out_apk" "$BUILD_DIR/mayphus-node.apk"
    echo "[android/build][$flavor] built $BUILD_DIR/mayphus-hw, $out_apk, and $BUILD_DIR/mayphus-node.apk"
  else
    echo "[android/build][$flavor] built $out_apk"
  fi
}

for fl in "${FLAVORS[@]}"; do
  build_apk "$fl"
done
