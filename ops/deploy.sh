#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_ROOT="${MAYPHUS_REPO_DIR:-$(cd "$SCRIPT_DIR/.." && pwd)}"
cd "$ENGINE_ROOT"

if [ -f "$ENGINE_ROOT/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  . "$ENGINE_ROOT/.env.local"
  set +a
fi

: "${HUB_HOST:?Set HUB_HOST in .env.local or environment (e.g. HUB_HOST=my-hub)}"
HUB_REPO_DIR="${HUB_REPO_DIR:-workspace/mayphus}"
HUB_SERVICE="${HUB_SERVICE:-mayphus.service}"
HUB_HEALTH_URL="${HUB_HEALTH_URL:-http://127.0.0.1:9123/health}"

echo "=== 1. Run Rust & Device Tests ==="
cargo test --workspace --exclude mayphus-android
cargo test -p mayphus --all-features
(cd devices/android && python3 -m unittest discover -s test -p "test_*.py")
(cd devices/echo-dot && python3 -m unittest discover -s test -p "test_*.py")

echo "=== 2. Sync & Rebuild ${HUB_HOST} mayphus-cli ==="
ssh "$HUB_HOST" "
  set -euo pipefail
  export PATH=\"\$HOME/.cargo/bin:\$PATH\"
  cd \"$HUB_REPO_DIR\"
  git fetch origin main
  git reset --hard origin/main
  cargo build -p mayphus-cli --release
  systemctl --user restart \"$HUB_SERVICE\"
  sleep 1
  curl -fsS \"$HUB_HEALTH_URL\"
  echo ''
"
echo "Deploy complete."
