#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SDK_DIR="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
BUILD_TOOLS="${ANDROID_BUILD_TOOLS:-$SDK_DIR/build-tools/35.0.0}"
PLATFORM_JAR="${ANDROID_PLATFORM_JAR:-$SDK_DIR/platforms/android-35/android.jar}"
NDK_CC="${ANDROID_NDK_CC:-$SDK_DIR/ndk/27.0.12077973/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android35-clang}"
NDK_AR="${ANDROID_NDK_AR:-$SDK_DIR/ndk/27.0.12077973/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-ar}"
RUST_DIR="$ROOT_DIR/../.."
RUST_SO="$RUST_DIR/target/aarch64-linux-android/release/libmayphus_android.so"

BUILD_DIR="$ROOT_DIR/build"
APP_DIR="$ROOT_DIR/app"
OBJ_DIR="$BUILD_DIR/obj"
GEN_DIR="$BUILD_DIR/gen"
RES_DIR="$BUILD_DIR/res"
DEX_DIR="$BUILD_DIR/dex"
KEYSTORE="$BUILD_DIR/debug.keystore"

mkdir -p "$BUILD_DIR" "$OBJ_DIR" "$GEN_DIR" "$RES_DIR" "$DEX_DIR"

for tool in "$BUILD_TOOLS/aapt2" "$BUILD_TOOLS/d8" "$BUILD_TOOLS/zipalign" "$BUILD_TOOLS/apksigner" "$PLATFORM_JAR" "$NDK_CC"; do
  if [ ! -e "$tool" ]; then
    echo "[android/build] ERROR: missing toolchain file: $tool" >&2
    exit 1
  fi
done

echo "[android/build] compiling native mayphus-hw..."
"$NDK_CC" -O2 -Wall -Wextra -pthread -lm "$ROOT_DIR/native/mayphus-hw.c" -o "$BUILD_DIR/mayphus-hw"

MAYPHUS_PROFILE="${MAYPHUS_PROFILE:-default}"
echo "[android/build] compiling Rust libmayphus_android.so (arm64-v8a, profile=$MAYPHUS_PROFILE)..."
(cd "$RUST_DIR" && \
  MAYPHUS_PROFILE="$MAYPHUS_PROFILE" \
  CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_CC" \
  CC_aarch64_linux_android="$NDK_CC" \
  AR_aarch64_linux_android="$NDK_AR" \
  cargo build -p mayphus-android --target aarch64-linux-android --release)

echo "[android/build] compiling resources with aapt2..."
rm -rf "$RES_DIR" "$GEN_DIR" "$OBJ_DIR" "$DEX_DIR"
mkdir -p "$RES_DIR" "$GEN_DIR" "$OBJ_DIR" "$DEX_DIR"

"$BUILD_TOOLS/aapt2" compile --dir "$APP_DIR/res" -o "$RES_DIR/res.zip"
"$BUILD_TOOLS/aapt2" link \
  -o "$BUILD_DIR/unaligned.apk" \
  -I "$PLATFORM_JAR" \
  --manifest "$APP_DIR/AndroidManifest.xml" \
  --java "$GEN_DIR" \
  --min-sdk-version 28 \
  --target-sdk-version 35 \
  "$RES_DIR/res.zip"

echo "[android/build] compiling Java sources..."
mapfile_srcs=()
while IFS= read -r -d '' f; do
  mapfile_srcs+=("$f")
done < <(find "$APP_DIR/src" "$GEN_DIR" -name '*.java' -print0)

javac --release 17 -cp "$PLATFORM_JAR" -d "$OBJ_DIR" "${mapfile_srcs[@]}"

echo "[android/build] dexing with d8..."
mapfile_cls=()
while IFS= read -r -d '' f; do
  mapfile_cls+=("$f")
done < <(find "$OBJ_DIR" -name '*.class' -print0)

"$BUILD_TOOLS/d8" --min-api 28 --lib "$PLATFORM_JAR" --output "$DEX_DIR" "${mapfile_cls[@]}"

echo "[android/build] packaging & signing APK..."
python3 - "$BUILD_DIR/unaligned.apk" "$DEX_DIR/classes.dex" "$RUST_SO" "$BUILD_DIR/with-dex.apk" <<'PY'
import shutil
import sys
import zipfile

src_apk, dex_path, so_path, out_apk = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
shutil.copyfile(src_apk, out_apk)
with zipfile.ZipFile(out_apk, "a", compression=zipfile.ZIP_DEFLATED) as zf:
    zf.write(dex_path, "classes.dex")
    zf.write(so_path, "lib/arm64-v8a/libmayphus_android.so")
PY

"$BUILD_TOOLS/zipalign" -f 4 "$BUILD_DIR/with-dex.apk" "$BUILD_DIR/aligned.apk"

if [ ! -f "$KEYSTORE" ]; then
  keytool -genkeypair -v \
    -keystore "$KEYSTORE" \
    -alias mayphus \
    -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass mayphus -keypass mayphus \
    -dname "CN=Mayphus,O=Mayphus,C=CN" >/dev/null 2>&1
fi

"$BUILD_TOOLS/apksigner" sign \
  --ks "$KEYSTORE" \
  --ks-key-alias mayphus \
  --ks-pass pass:mayphus \
  --key-pass pass:mayphus \
  --out "$BUILD_DIR/mayphus-node.apk" \
  "$BUILD_DIR/aligned.apk"

rm -f "$BUILD_DIR/unaligned.apk" "$BUILD_DIR/with-dex.apk" "$BUILD_DIR/aligned.apk" "$BUILD_DIR/mayphus-node.apk.idsig"
echo "[android/build] built $BUILD_DIR/mayphus-hw and $BUILD_DIR/mayphus-node.apk"
