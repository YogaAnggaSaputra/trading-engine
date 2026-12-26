#!/usr/bin/env bash
# Pasang bot uang asli di VPS Ubuntu/Debian. Jalankan sebagai root dari folder hasil ekstrak: bash install.sh
# Aman diulang: memperbarui program, key yang sudah tersimpan tidak ditanyakan lagi.
set -euo pipefail
cd "$(dirname "$0")"
[[ $EUID -eq 0 ]] || { echo "Jalankan sebagai root (sudo bash install.sh)"; exit 1; }
[[ $(uname -m) == x86_64 ]] || { echo "BERHENTI: VPS harus x86_64 (Intel/AMD), bukan ARM."; exit 1; }
ENVF=/etc/trading-engine/env
LIVE_MARK=/var/lib/trading-engine/.sudah-live

echo "== 1/5 Cek akses ke Binance dari VPS ini"
command -v curl >/dev/null || { apt-get update -qq; apt-get install -y -qq curl ca-certificates >/dev/null; }
code=$(curl -s -o /dev/null -m 15 -w '%{http_code}' https://fapi.binance.com/fapi/v1/ping || true)
if [[ $code != 200 ]]; then
    echo "BERHENTI: Binance Futures menjawab '$code' dari lokasi ini. 451/403 berarti negara VPS diblokir Binance: ganti lokasi VPS."
    exit 1
fi

echo "== 2/5 Paket, jam, dan firewall"
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq ca-certificates curl chrony sqlite3 ufw openssl >/dev/null
systemctl enable --now chrony >/dev/null 2>&1
# Port SSH yang sedang dipakai harus tetap terbuka, kalau tidak pemilik VPS terkunci di luar.
ssh_port=$(sshd -T 2>/dev/null | awk '$1=="port"{p=$2} END{print p}') || true
ufw allow "${ssh_port:-22}"/tcp >/dev/null
[[ -z ${SSH_CONNECTION:-} ]] || ufw allow "${SSH_CONNECTION##* }"/tcp >/dev/null
ufw default deny incoming >/dev/null
ufw --force enable >/dev/null

echo "== 3/5 Program"
id -u trader >/dev/null 2>&1 || useradd --system --home /opt/trading-engine --shell /usr/sbin/nologin trader
install -d -o trader -g trader /var/lib/trading-engine /var/log/trading-engine /var/backups/trading-engine
install -d /opt/trading-engine/bin /opt/trading-engine/scripts
install -d -o root -g trader -m 750 /etc/trading-engine
systemctl stop trading-engine 2>/dev/null || true
install -m 755 trading-engine-daemon trading-engine-cli /opt/trading-engine/bin/
install -m 755 backup-db.sh /opt/trading-engine/scripts/
install -m 755 bot.sh /usr/local/bin/bot
install -o root -g trader -m 640 live-5usd.toml /etc/trading-engine/production.toml
install -m 644 trading-engine.service trading-engine-backup.service trading-engine-backup.timer /etc/systemd/system/
install -d /etc/tmpfiles.d
echo 'e /var/log/trading-engine - - - 14d' > /etc/tmpfiles.d/trading-engine.conf
systemctl daemon-reload

echo "== 4/5 API key"
if [[ ! -s $ENVF ]]; then
    echo "Alamat IP VPS ini: $(curl -4 -s -m 10 https://api.ipify.org || hostname -I)"
    echo "Di Binance: buat API key, izinkan Futures, JANGAN izinkan withdraw, batasi hanya untuk IP di atas."
    echo "Tempel di sini (tidak akan tampil di layar)."
    read -rsp "API key: " k; echo
    read -rsp "Secret key: " s; echo
    [[ $k =~ ^[A-Za-z0-9]{40,}$ && $s =~ ^[A-Za-z0-9]{40,}$ ]] || { echo "BERHENTI: key tidak lengkap, ulangi bash install.sh"; exit 1; }
    ( umask 077
      printf 'BINANCE_FUTURES_API_KEY=%s\nBINANCE_FUTURES_API_SECRET=%s\nMUSE_API_BEARER_TOKEN=%s\nMUSE_API_HMAC_SECRET=%s\n' \
          "$k" "$s" "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" > "$ENVF" )
fi

echo "== 5/5 Cek akun (hanya membaca)"
# Bot yang sudah pernah jalan boleh sedang memegang posisi miliknya sendiri.
if [[ ! -e $LIVE_MARK ]]; then
    if ! bot cek; then
        read -rp "Hapus key yang tersimpan supaya bisa diisi ulang? (y/t) " a
        [[ $a == y ]] && rm -f "$ENVF"
        echo "BERHENTI: bot belum dijalankan. Perbaiki yang di atas, lalu ulangi: bash install.sh"
        exit 1
    fi
    echo
    echo "Bot akan memakai UANG ASLI: tiap posisi bisa rugi sampai sekitar 10% saldo, dan saldo bisa habis."
    read -rp "Ketik LIVE untuk menyalakan: " a
    [[ $a == LIVE ]] || { echo "Tidak dinyalakan. Nanti: bash install.sh"; exit 0; }
    touch "$LIVE_MARK"
fi
systemctl enable --now trading-engine-backup.timer trading-engine >/dev/null 2>&1
echo "Bot menyala. Sekitar 5 menit pertama memuat data. Lihat: bot status, bot log"
if ! tailscale serve status 2>/dev/null | grep -q 8080; then
    read -rp "Pantau dari HP lewat Tailscale? (y/t) " a || a=t
    # Gagal di sini tidak mengganggu bot yang sudah menyala.
    [[ $a != y ]] || bot hp || echo "Belum tersambung ke HP. Bot tetap jalan. Coba lagi: bot hp"
fi
