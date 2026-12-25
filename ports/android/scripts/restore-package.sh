#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "${1:-}" ]; then
  echo "Usage: $0 <android.package.name>" >&2
  exit 1
fi

PKG="$1"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/adb.sh
source "$ROOT_DIR/scripts/adb.sh"

ensure_adb_root
adb_cmd shell pm enable "$PKG"
echo "[android] re-enabled $PKG. Remove it from flavors/appliance/config/packages.disable if you want this change to persist across make deploy."
