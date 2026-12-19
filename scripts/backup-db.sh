#!/usr/bin/env bash
set -euo pipefail

# Online safe backup + integrity verification for SQLite WAL operational database
BACKUP_DIR="${1:-/var/backups/trading-engine}"
DB_PATH="${2:-/var/lib/trading-engine/engine.db}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT_DB="${BACKUP_DIR}/engine_${STAMP}.db"

mkdir -p "$BACKUP_DIR"
sqlite3 "$DB_PATH" ".backup '${OUT_DB}'"

# Verify backup integrity before compressing (never trust an unchecked backup!)
CHECK="$(sqlite3 "$OUT_DB" "PRAGMA integrity_check;")"
if [[ "$CHECK" != "ok" ]]; then
  echo "ERROR: SQLite backup integrity check failed: ${CHECK}" >&2
  rm -f "$OUT_DB"
  exit 1
fi

gzip -f "$OUT_DB"

# Keep last 14 daily compressed backups locally (sync off-VPS via rclone/rsync)
find "$BACKUP_DIR" -name "engine_*.db.gz" -mtime +14 -delete
echo "Backup verified (integrity_check=ok) & written: ${OUT_DB}.gz"
