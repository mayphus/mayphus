#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ESP32_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_DIR="$(cd "$ESP32_DIR/../.." && pwd)"

PROFILE="${MAYPHUS_PROFILE:-default}"
REMOTE_HOST="${ESP32_BUILD_HOST:-pb62}"
REMOTE_DIR="${ESP32_REMOTE_DIR:-~/workspace/mayphus-esp32-build}"
PORT="${ESP32_PORT:-/dev/ttyACM2}"
FLASH="${FLASH:-1}"
MAX_APP_BYTES=4128768 # 0x3f0000 ota_0 slot limit

echo "Syncing unified repo slice (Cargo.toml, core/, profiles/, platforms/esp32/) to $REMOTE_HOST:$REMOTE_DIR (profile=$PROFILE)..."
ssh "$REMOTE_HOST" "mkdir -p $REMOTE_DIR/core $REMOTE_DIR/profiles $REMOTE_DIR/platforms/esp32"
rsync -az "$REPO_DIR/Cargo.toml" "$REMOTE_HOST:$REMOTE_DIR/Cargo.toml"
rsync -az --delete --exclude target "$REPO_DIR/core/" "$REMOTE_HOST:$REMOTE_DIR/core/"
rsync -az --delete "$REPO_DIR/profiles/" "$REMOTE_HOST:$REMOTE_DIR/profiles/"
rsync -az --delete \
  --exclude target \
  --exclude build \
  --exclude .embuild \
  --exclude .compat-lib \
  --exclude logic \
  "$ESP32_DIR/" "$REMOTE_HOST:$REMOTE_DIR/platforms/esp32/"

echo "Building unified mayphus-esp32 firmware on $REMOTE_HOST..."
ssh "$REMOTE_HOST" bash -s -- "$REMOTE_DIR" "$PROFILE" "$MAX_APP_BYTES" <<'REMOTE_EOF'
set -euo pipefail
REMOTE_DIR="${1/#\~/$HOME}"
PROFILE="$2"
MAX_APP_BYTES="$3"

# Preserve compat libs staged in REMOTE_DIR/.compat-lib for IDF v5.3.3 esp-clang on Ubuntu 26.04.
if [ -d "$REMOTE_DIR/.compat-lib" ]; then
  export LD_LIBRARY_PATH="$REMOTE_DIR/.compat-lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
export PATH="$HOME/.cargo/bin:$PATH"
source "$HOME/export-esp.sh"
cd "$REMOTE_DIR/platforms/esp32"
mkdir -p build
printf 'CONFIG_PARTITION_TABLE_CUSTOM_FILENAME="%s/partitions.csv"\n' "$PWD" > build/partitions.defaults
export ESP_IDF_SDKCONFIG_DEFAULTS="$PWD/sdkconfig.defaults;$PWD/build/partitions.defaults"
export MAYPHUS_PROFILE="$PROFILE"

cargo +esp build --release
espflash save-image --chip esp32s3 target/xtensa-esp32s3-espidf/release/mayphus-esp32 build/mayphus-esp32.bin
SIZE=$(stat -c%s build/mayphus-esp32.bin)
echo "App binary size: $SIZE bytes (limit $MAX_APP_BYTES)"
test "$SIZE" -le "$MAX_APP_BYTES"
REMOTE_EOF

if [[ "$FLASH" == "1" ]]; then
  echo "Flashing ONLY ota_0 at 0x20000 on $REMOTE_HOST:$PORT..."
  ssh "$REMOTE_HOST" bash -s -- "$REMOTE_DIR" "$PORT" <<'FLASH_EOF'
set -euo pipefail
REMOTE_DIR="${1/#\~/$HOME}"
PORT="$2"
cd "$REMOTE_DIR/platforms/esp32"
/home/mayphus/.espressif/python_env/idf6.0_py3.14_env/bin/esptool \
  --chip esp32s3 --port "$PORT" --baud 921600 \
  --after hard-reset write-flash 0x20000 build/mayphus-esp32.bin
FLASH_EOF
fi
