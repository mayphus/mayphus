#!/usr/bin/env bash
# Pull the newest encrypted Mayphus state snapshot off the hub onto this machine.
# Reads HUB_HOST and optional HUB_BACKUP_DIR from repo-root .env.local or environment.
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_ROOT="${MAYPHUS_REPO_DIR:-$(cd "$SCRIPT_DIR/.." && pwd)}"

if [ -f "$ENGINE_ROOT/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  . "$ENGINE_ROOT/.env.local"
  set +a
fi

: "${HUB_HOST:?Set HUB_HOST in .env.local or environment (e.g. HUB_HOST=my-hub)}"
HUB_BACKUP_DIR="${HUB_BACKUP_DIR:-mayphus-backups}"
DEST="${MAYPHUS_OFFBOX_DIR:-$HOME/mayphus-backups}"
LOG="${MAYPHUS_OFFBOX_LOG:-$HOME/Library/Logs/mayphus-offbox-backup.log}"
KEEP="${MAYPHUS_OFFBOX_KEEP:-8}"

mkdir -p "$DEST" "$(dirname "$LOG")"
exec >>"$LOG" 2>&1
echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] off-box backup start"

if ! ssh -o BatchMode=yes -o ConnectTimeout=15 "$HUB_HOST" true 2>/dev/null; then
  echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] $HUB_HOST unreachable, will retry next run"
  exit 0
fi

# Key first, so any archive that lands here is decryptable on its own.
scp -q "${HUB_HOST}:${HUB_BACKUP_DIR}/.backup-key" "$DEST/.backup-key.partial"
chmod 600 "$DEST/.backup-key.partial"
mv -f "$DEST/.backup-key.partial" "$DEST/.backup-key"

NEWEST="$(ssh -o BatchMode=yes "$HUB_HOST" "ls -1t \"$HUB_BACKUP_DIR\"/mayphus-state-*.tar.gz.gpg 2>/dev/null | head -1")"
if [ -z "$NEWEST" ]; then
  echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] no archives on $HUB_HOST yet"
  exit 0
fi

NAME="$(basename "$NEWEST")"
if [ -f "$DEST/$NAME" ]; then
  echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] already have $NAME"
else
  scp -q "${HUB_HOST}:${NEWEST}" "$DEST/$NAME.partial"
  if gpg --batch --quiet --decrypt --passphrase-file "$DEST/.backup-key" \
       --output - >/dev/null "$DEST/$NAME.partial" 2>/dev/null; then
    mv -f "$DEST/$NAME.partial" "$DEST/$NAME"
    echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] pulled $NAME ($(du -h "$DEST/$NAME" | awk '{print $1}')) and verified"
  else
    rm -f "$DEST/$NAME.partial"
    echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] ERROR: $NAME failed verification"
    exit 1
  fi
fi

{ ls -1t "$DEST"/mayphus-state-*.tar.gz.gpg 2>/dev/null || true; } | tail -n +$((KEEP + 1)) | while read -r old; do
  rm -f "$old"
  echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] pruned $(basename "$old")"
done

echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] off-box backup ok"
