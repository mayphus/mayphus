#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_ROOT="${MAYPHUS_REPO_DIR:-$(cd "$SCRIPT_DIR/.." && pwd)}"

if [ -f "$ENGINE_ROOT/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  . "$ENGINE_ROOT/.env.local"
  set +a
fi

BUILD_HOST="${BUILD_HOST:-${HUB_HOST:-}}"
: "${BUILD_HOST:?Set BUILD_HOST (or HUB_HOST) in .env.local or environment}"
: "${PI_HOST:?Set PI_HOST in .env.local or environment (e.g. PI_HOST=pi@192.168.1.50)}"

BUILD_REPO_DIR="${BUILD_REPO_DIR:-workspace/mayphus}"
PI_BIN_REMOTE="${PI_BIN_REMOTE:-.local/bin/mayphus}"
PI_HEALTH_URL="${PI_HEALTH_URL:-http://127.0.0.1:9130/health}"
TMP_BIN="$(mktemp "${TMPDIR:-/tmp}/mayphus-arm64.XXXXXX")"
trap 'rm -f "$TMP_BIN"' EXIT

echo "=== 1. Cross-compile mayphus-cli (aarch64-unknown-linux-gnu) on ${BUILD_HOST} ==="
ssh "$BUILD_HOST" "
  set -euo pipefail
  export PATH=\"\$HOME/.cargo/bin:\$PATH\"
  cd \"$BUILD_REPO_DIR\"
  git fetch origin main
  git reset --hard origin/main
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
  CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
  cargo build -p mayphus-cli --target aarch64-unknown-linux-gnu --release --features media
"

echo "=== 2. Copy binary & kiosk config to ${PI_HOST} & restart ==="
scp -q -o StrictHostKeyChecking=accept-new \
  "${BUILD_HOST}:${BUILD_REPO_DIR}/target/aarch64-unknown-linux-gnu/release/mayphus" \
  "$TMP_BIN"
PI_BIN_DIR="$(dirname "$PI_BIN_REMOTE")"
ssh -o StrictHostKeyChecking=accept-new "$PI_HOST" \
  "mkdir -p \"$PI_BIN_DIR\" /tmp/mayphus-kiosk-stage"
scp -q -o StrictHostKeyChecking=accept-new "$TMP_BIN" "${PI_HOST}:${PI_BIN_REMOTE}.new"
scp -q -o StrictHostKeyChecking=accept-new \
  "${SCRIPT_DIR}/pi4/mayphus-kiosk-launch.sh" \
  "${SCRIPT_DIR}/pi4/mayphus-kiosk.service" \
  "${PI_HOST}:/tmp/mayphus-kiosk-stage/"
ssh -o StrictHostKeyChecking=accept-new "$PI_HOST" "
  set -euo pipefail
  chmod +x \"${PI_BIN_REMOTE}.new\" && mv -f \"${PI_BIN_REMOTE}.new\" \"${PI_BIN_REMOTE}\"
  sudo install -m 0755 /tmp/mayphus-kiosk-stage/mayphus-kiosk-launch.sh /usr/local/bin/mayphus-kiosk-launch.sh
  sudo install -m 0644 /tmp/mayphus-kiosk-stage/mayphus-kiosk.service /etc/systemd/system/mayphus-kiosk.service
  rm -rf /tmp/mayphus-kiosk-stage
  sudo systemctl daemon-reload
  sudo systemctl restart mayphus.service
  sudo systemctl restart mayphus-kiosk.service
  sleep 1
  curl -fsS \"$PI_HEALTH_URL\" && echo ''
"
