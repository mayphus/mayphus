#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ -f "$ROOT_DIR/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  source "$ROOT_DIR/.env.local"
  set +a
fi

ESP_HOST="${ESP_HOST:-local}"
ESP_PORT="${ESP_PORT:-}"
FLASH="${FLASH:-1}"
REMOTE_DIR="${ESP_REMOTE_DIR:-~/workspace/mayphus/ports/esp32}"
MAX_APP_BYTES=4128768 # 0x3f0000 ota_0 slot limit

run_build_and_flash() {
  local work_dir="$1"
  local do_flash="$2"
  local port="$3"
  local extra_ld="$4"

  set -euo pipefail
  work_dir="${work_dir/#\~/$HOME}"
  [ -f "$HOME/export-esp.sh" ] && source "$HOME/export-esp.sh"
  export PATH="$HOME/.cargo/bin:$PATH"
  if [ -n "$extra_ld" ]; then
    export LD_LIBRARY_PATH="${extra_ld}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  fi
  cd "$work_dir"
  mkdir -p build
  printf 'CONFIG_PARTITION_TABLE_CUSTOM_FILENAME="%s/partitions.csv"\n' "$PWD" > build/partitions.defaults
  export ESP_IDF_SDKCONFIG_DEFAULTS="$PWD/sdkconfig.defaults;$PWD/build/partitions.defaults"

  local cargo_cmd="cargo"
  if command -v rustup >/dev/null 2>&1 && rustup toolchain list | grep -q '^esp'; then
    cargo_cmd="cargo +esp"
  fi
  $cargo_cmd build --release

  espflash save-image --chip esp32s3 \
    target/xtensa-esp32s3-espidf/release/mayphus-esp32 \
    build/mayphus-esp32.bin
  local size
  size="$(wc -c < build/mayphus-esp32.bin | tr -d ' ')"
  echo "[esp32] app binary size: ${size} bytes (limit ${MAX_APP_BYTES})"
  test "$size" -le "$MAX_APP_BYTES"

  if [ "$do_flash" = "1" ]; then
    local port_args=()
    [ -n "$port" ] && port_args=(--port "$port")
    echo "[esp32] flashing ota_0 at 0x20000 (preserves NVS/Wi-Fi)${port:+ ($port)}..."
    espflash write-bin --non-interactive --chip esp32s3 "${port_args[@]}" 0x20000 build/mayphus-esp32.bin
  fi
}

if [ "$ESP_HOST" = "local" ] && command -v espflash >/dev/null 2>&1; then
  echo "[esp32] building locally..."
  run_build_and_flash "$ROOT_DIR" "$FLASH" "$ESP_PORT" "${ESP_EXTRA_LD_PATH:-}"
  echo "[esp32] done."
  exit 0
fi

if [ "$ESP_HOST" = "local" ]; then
  echo "[esp32] ERROR: local espflash not found. Install espup/espflash or set ESP_HOST=<ssh-host> (e.g. in ports/esp32/.env.local)." >&2
  exit 1
fi

echo "[esp32] syncing ports/esp32/ to ${ESP_HOST}:${REMOTE_DIR}..."
ssh "$ESP_HOST" "mkdir -p ${REMOTE_DIR}"
rsync -az --delete \
  --exclude 'target/' \
  --exclude 'build/' \
  --exclude '.embuild/' \
  --exclude '.env.local' \
  "$ROOT_DIR/" "${ESP_HOST}:${REMOTE_DIR}/"

echo "[esp32] building${FLASH:+ (FLASH=$FLASH)} on ${ESP_HOST}..."
ssh "$ESP_HOST" "bash -s -- $(printf '%q ' "$REMOTE_DIR" "$FLASH" "$ESP_PORT" "${ESP_EXTRA_LD_PATH:-}" "$MAX_APP_BYTES")" <<'REMOTE_EOF'
set -euo pipefail
work_dir="${1/#\~/$HOME}"
do_flash="$2"
port="$3"
extra_ld="$4"
max_bytes="$5"

[ -f "$HOME/export-esp.sh" ] && source "$HOME/export-esp.sh"
export PATH="$HOME/.cargo/bin:$PATH"
if [ -n "$extra_ld" ]; then
  export LD_LIBRARY_PATH="${extra_ld}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
cd "$work_dir"
mkdir -p build
printf 'CONFIG_PARTITION_TABLE_CUSTOM_FILENAME="%s/partitions.csv"\n' "$PWD" > build/partitions.defaults
export ESP_IDF_SDKCONFIG_DEFAULTS="$PWD/sdkconfig.defaults;$PWD/build/partitions.defaults"

cargo_cmd="cargo"
if command -v rustup >/dev/null 2>&1 && rustup toolchain list | grep -q '^esp'; then
  cargo_cmd="cargo +esp"
fi
$cargo_cmd build --release

espflash save-image --chip esp32s3 \
  target/xtensa-esp32s3-espidf/release/mayphus-esp32 \
  build/mayphus-esp32.bin
size="$(wc -c < build/mayphus-esp32.bin | tr -d ' ')"
echo "[esp32] app binary size: ${size} bytes (limit ${max_bytes})"
test "$size" -le "$max_bytes"

if [ "$do_flash" = "1" ]; then
  port_args=()
  [ -n "$port" ] && port_args=(--port "$port")
  echo "[esp32] flashing ota_0 at 0x20000 (preserves NVS/Wi-Fi)${port:+ ($port)}..."
  espflash write-bin --non-interactive --chip esp32s3 "${port_args[@]}" 0x20000 build/mayphus-esp32.bin
fi
REMOTE_EOF

echo "[esp32] done."
