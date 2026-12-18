#!/usr/bin/env bash
set -euo pipefail

# Online safe backup for SQLite WAL operational database + config
BACKUP_DIR="${1:-/var/backups/trading-engine}"
DB_PATH="${2:-/var/lib/trading-engine/engine.db}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"

mkdir -p "$BACKUP_DIR"
sqlite3 "$DB_PATH" ".backup '${BACKUP_DIR}/engine_${STAMP}.db'"
gzip -f "${BACKUP_DIR}/engine_${STAMP}.db"

# Keep last 14 daily compressed backups locally (sync off-VPS via rclone/rsync)
find "$BACKUP_DIR" -name "engine_*.db.gz" -mtime +14 -delete
echo "Backup written: ${BACKUP_DIR}/engine_${STAMP}.db.gz"
