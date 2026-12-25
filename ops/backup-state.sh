#!/usr/bin/env bash
# Nightly encrypted snapshot of Mayphus state.
#
# Writes to a *different physical disk* than the root filesystem (set
# MAYPHUS_BACKUP_DIR in ~/.mayphus/backup.env or .env.local), so a root-disk
# failure does not take the brain's memory with it. Payload: consistent sqlite
# snapshot (VACUUM INTO, so no WAL tearing), memory/, small json state, and the
# server env (which holds the API keys) — all GPG-encrypted before it touches disk.
#
# Run by mayphus-backup.timer daily. Exit non-zero on failure so the watchdog sees it.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_ROOT="${MAYPHUS_REPO_DIR:-$(cd "$SCRIPT_DIR/.." && pwd)}"
HOME_DIR="${HOME:-/home/mayphus}"
STATE_DIR="${MAYPHUS_DATA_DIR:-$HOME_DIR/.mayphus}"

for env_file in "$STATE_DIR/backup.env" "$ENGINE_ROOT/.env.local"; do
  if [ -f "$env_file" ]; then
    set -a
    # shellcheck disable=SC1090
    . "$env_file"
    set +a
  fi
done

DEST_ROOT="${MAYPHUS_BACKUP_DIR:-$HOME_DIR/mayphus-backups}"
KEEP="${MAYPHUS_BACKUP_KEEP:-7}"
KEY_FILE="$STATE_DIR/.backup-key"
STAMP="$(date +%Y%m%d-%H%M)"
NAME="mayphus-state-$STAMP.tar.gz.gpg"
LOG="$HOME_DIR/.local/state/mayphus-backup.log"

mkdir -p "$(dirname "$LOG")" "$DEST_ROOT"
exec >>"$LOG" 2>&1
echo "[$(date -Is)] backup start -> $DEST_ROOT/$NAME"

if [ ! -d "$STATE_DIR" ]; then
  echo "ERROR: state dir $STATE_DIR missing"
  exit 1
fi

if [ ! -f "$KEY_FILE" ]; then
  umask 077
  openssl rand -base64 32 >"$KEY_FILE"
  chmod 600 "$KEY_FILE"
  cp -f "$KEY_FILE" "$DEST_ROOT/.backup-key"
  chmod 600 "$DEST_ROOT/.backup-key"
  echo "generated new backup key (copy also written next to the archives)"
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/mayphus-backup.XXXXXX")"
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

DATA="$WORK/data"
mkdir -p "$DATA"

# 1. Consistent sqlite snapshot using Python stdlib sqlite3 (no Node.js dependency).
if [ -f "$STATE_DIR/mayphus.db" ]; then
  python3 - "$STATE_DIR/mayphus.db" "$DATA/mayphus.db" <<'PY'
import sqlite3, sys
src, dst = sys.argv[1], sys.argv[2]
con = sqlite3.connect(src, timeout=5.0)
try:
    con.execute("PRAGMA busy_timeout = 5000;")
    con.execute(f"VACUUM INTO '{dst.replace(chr(39), chr(39) * 2)}'")
finally:
    con.close()
PY
fi

# 2. Assemble the payload (small by design: no APK, no old backups, no cache).
if [ -d "$STATE_DIR/memory" ]; then
  cp -a "$STATE_DIR/memory" "$DATA/memory"
fi
for f in mcp.json media-progress.json node.env server.env auth.json config.json saved-places.json MEMORY.md; do
  [ -f "$STATE_DIR/$f" ] && cp -a "$STATE_DIR/$f" "$DATA/$f"
done

tar czf "$WORK/payload.tar.gz" -C "$DATA" .

# 3. Encrypt, write atomically, then prune.
gpg --batch --yes --quiet --symmetric --cipher-algo AES256 \
  --passphrase-file "$KEY_FILE" --output "$WORK/$NAME" "$WORK/payload.tar.gz"
install -m 600 "$WORK/$NAME" "$DEST_ROOT/$NAME.partial"
mv -f "$DEST_ROOT/$NAME.partial" "$DEST_ROOT/$NAME"

SIZE="$(du -h "$DEST_ROOT/$NAME" | awk '{print $1}')"
echo "[$(date -Is)] wrote $NAME ($SIZE)"

{ ls -1t "$DEST_ROOT"/mayphus-state-*.tar.gz.gpg 2>/dev/null || true; } | tail -n +$((KEEP + 1)) | while read -r old; do
  rm -f "$old"
  echo "pruned $(basename "$old")"
done

echo "[$(date -Is)] backup ok"
