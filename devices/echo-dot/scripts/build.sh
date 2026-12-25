#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "$ROOT_DIR/../.." && pwd)"
RUST_DIR="$REPO_ROOT"
BUILD_DIR="$ROOT_DIR/build"

SDK_DIR="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
NDK_DIR="${ANDROID_NDK_HOME:-$SDK_DIR/ndk/27.0.12077973}"
HOST_TAG="darwin-x86_64"
if [ ! -d "$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG" ]; then
  HOST_TAG="linux-x86_64"
fi
NDK_BIN="$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG/bin"
NDK_CC="${ECHO_DOT_NDK_CC:-$NDK_BIN/armv7a-linux-androideabi24-clang}"
NDK_AR="${ECHO_DOT_NDK_AR:-$NDK_BIN/llvm-ar}"
NDK_RANLIB="${ECHO_DOT_NDK_RANLIB:-$NDK_BIN/llvm-ranlib}"

mkdir -p "$BUILD_DIR"

for tool in "$NDK_CC" "$NDK_AR" "$NDK_RANLIB"; do
  if [ ! -x "$tool" ]; then
    echo "[echo-dot/build] ERROR: missing NDK tool: $tool" >&2
    exit 1
  fi
done

echo "[echo-dot/build] compiling mayphus-echo-audio + local DSP + microWakeWord (armv7a-linux-androideabi24)..."
"$NDK_CC" -O3 -mcpu=cortex-a53 -mfpu=neon-vfpv4 -fno-math-errno -Wall -Wextra -fPIE -pie \
  -I "$ROOT_DIR/native" \
  -I "$ROOT_DIR/native/mww" \
  "$ROOT_DIR/native/mayphus-echo-audio.c" \
  "$ROOT_DIR/native/mixer_backend.c" \
  "$ROOT_DIR/native/dtln_aec.c" \
  "$ROOT_DIR/native/local_dsp.c" \
  "$ROOT_DIR/native/sherpa_kws.c" \
  "$ROOT_DIR/native/ntp.c" \
  "$ROOT_DIR/native/mww/mww_features.c" \
  "$ROOT_DIR/native/mww/mww_model.c" \
  -ldl -lm \
  -o "$BUILD_DIR/mayphus-echo-audio"

if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -qx "armv7-linux-androideabi"; then
    echo "[echo-dot/build] installing Rust target armv7-linux-androideabi..."
    rustup target add armv7-linux-androideabi
  fi
fi

echo "[echo-dot/build] cross-compiling mayphus-node (armv7-linux-androideabi)..."
(
  cd "$RUST_DIR"
  ANDROID_NDK_HOME="$NDK_DIR" \
  CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER="$NDK_CC" \
  CC_armv7_linux_androideabi="$NDK_CC" \
  AR_armv7_linux_androideabi="$NDK_AR" \
  RANLIB_armv7_linux_androideabi="$NDK_RANLIB" \
  RUSTFLAGS="-C target-feature=+neon" \
  cargo build -p mayphus-cli --target armv7-linux-androideabi --release --no-default-features --features edge
)

cp "$RUST_DIR/target/armv7-linux-androideabi/release/mayphus" "$BUILD_DIR/mayphus-node"

# Clear DF_1_PIE (0x08000000) in DT_FLAGS_1 (0x6ffffffb) so Fire OS 5 linker stays quiet.
strip_df1_pie() {
  python3 - "$1" <<'PY'
import struct, sys

path = sys.argv[1]
with open(path, "r+b") as f:
    data = bytearray(f.read())
    if data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        sys.exit(0)
    e_phoff, = struct.unpack_from("<I", data, 28)
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 42)
    for i in range(e_phnum):
        off = e_phoff + i * e_phentsize
        p_type, p_offset, _vaddr, _paddr, p_filesz = struct.unpack_from("<IIIII", data, off)
        if p_type == 2:  # PT_DYNAMIC
            pos = p_offset
            end = p_offset + p_filesz
            while pos + 8 <= end:
                d_tag, d_val = struct.unpack_from("<II", data, pos)
                if d_tag == 0:
                    break
                if d_tag == 0x6ffffffb and (d_val & 0x08000000):
                    struct.pack_into("<I", data, pos + 4, d_val & ~0x08000000)
                pos += 8
            break
    f.seek(0)
    f.write(data)
    f.truncate()
PY
}
strip_df1_pie "$BUILD_DIR/mayphus-echo-audio"
strip_df1_pie "$BUILD_DIR/mayphus-node"

chmod 755 "$BUILD_DIR/mayphus-node" "$BUILD_DIR/mayphus-echo-audio"

echo "[echo-dot/build] built:"
ls -lh "$BUILD_DIR/mayphus-node" "$BUILD_DIR/mayphus-echo-audio"
