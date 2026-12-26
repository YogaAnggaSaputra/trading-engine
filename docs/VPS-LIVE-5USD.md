# Bot uang asli $5 di VPS

Izin pemilik 2026-12-25: uang asli, di VPS, uang dingin $5 yang boleh habis. Aturan: `config/live-5usd.toml`.

## Yang disiapkan pemilik
1. VPS Ubuntu 22.04/24.04, Intel/AMD (x86_64), RAM 2 GB atau lebih, IP sendiri. Pilih negara yang tidak diblokir Binance
   (jangan Amerika Serikat). Pemasang mengecek ini lebih dulu dan berhenti kalau diblokir.
2. Akun Binance Futures: isi sekitar 5 USDT di dompet Futures, tanpa posisi dan order lain, mode posisi One-way, mode aset Single-Asset.
   Jangan dipakai trading manual atau bot lain: bot menganggap semua posisi di akun itu miliknya.
3. API key asli: izinkan Futures, **jangan** izinkan withdraw, batasi ke IP VPS. Diketik hanya di layar VPS saat pemasang memintanya.

## Pasang
Buat paket di laptop (hanya program dan aturan, tanpa key), lalu kirim ke VPS:
```
python scripts/package_vps.py <folder hasil build Linux> <bot-vps.tar.gz>
scp bot-vps.tar.gz root@IP_VPS:
ssh root@IP_VPS
tar xzf bot-vps.tar.gz && bash bot-live/install.sh
```
Build Linux dari Windows: `pip install ziglang cargo-zigbuild`, `rustup target add x86_64-unknown-linux-gnu`, lalu
`cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.31 -p daemon -p cli`.

## Sehari-hari (di VPS)
| Perintah | Isi |
|---|---|
| `bot status` | saldo, posisi, pilihan jam terakhir, peringatan |
| `bot log` | log berjalan (Ctrl+C untuk keluar, bot tetap jalan) |
| `bot stop` | berhenti; posisi terbuka hanya dijaga stop di Binance |
| `bot tutup` | berhenti dan tutup semua posisi di harga pasar |
| `bot mulai` | menyala lagi, membuka kunci darurat kalau ada |
| `bot hp` | menyambungkan aplikasi HP lewat Tailscale |

Memperbarui program: ulangi langkah pasang. Key tidak ditanyakan lagi.

## Pantau dari HP
1. Pasang Tailscale di HP, masuk dengan akunmu, nyalakan.
2. Di VPS: `bot hp` (pemasang juga menawarkannya). Buka tautan yang muncul dan masuk dengan akun Tailscale yang sama.
3. Pasang `bot-pantau.apk` di HP, buka, isi nama yang ditampilkan `bot hp` (biasanya `bot-vps`).

Aplikasi 1.1.0 menampilkan siaran langsung dari bot tiap detik. Itu butuh paket VPS sejak 2026-12-26 pagi; dengan paket yang lebih lama
aplikasi tetap jalan, tapi menu Pasar, siaran langsung, dan isi mesinnya kosong.

Aplikasinya hanya membaca: tidak bisa membuka, menutup, atau mengubah posisi. Alamatnya hanya bisa dibuka dari jaringan Tailscale-mu,
tidak dari internet. Kalau jaringan itu dipakai orang lain juga, isi `OBSERVATORY_ACCESS_TOKEN` di `/etc/trading-engine/env`,
`systemctl restart trading-engine`, lalu ketik kode yang sama di aplikasi. Kode aplikasi ada di `mobile/`.

## Batas risiko
- Satu posisi, isolated, leverage paling tinggi 5x (makin lebar stop, makin kecil leverage).
- Order terkecil Binance $5, sebesar seluruh akun. Order itu boleh rugi sampai **10% saldo** (`min_order_risk_pct`, pilihan pemilik
  2026-12-26, sebelumnya 15%); pilihan yang butuh lebih dilewati, sekitar separuhnya di saldo $5. Harga yang melompati stop bisa membuat rugi lebih besar dari itu.
- Berhenti membuka posisi sesudah rugi 25% sehari atau 40% seminggu. Turun 70% dari saldo tertinggi: berhenti seterusnya.
- Empat rugi beruntun: jeda sekitar 6 jam, bukan terkunci. Batas lama (11/20/30%) membuat akun sekecil ini berhenti seterusnya di
  84% simulasi, karena satu stop saja sudah melewatinya.

## Yang sudah diuji (2026-12-25/26)
- Order terkecil ($5,1, XRPUSDT) di Binance demo, `DRILL_USDT=5.05`: 13 dari 13, termasuk stop yang benar-benar kena dan posisi ditutup
  bursa sendiri. Percobaan sebelumnya 11 dari 13: harga naik terus selama 6 menit sehingga stop kemungkinan besar tidak pernah tersentuh.
- Bot versi Linux di demo: 515 koin dinilai 18 detik sesudah pergantian jam, sekitar 110 MB RAM, tanpa peringatan. Nilai pemilih di Linux
  sama dengan hasil pelatihannya.
- Pemasang di Ubuntu 24.04 kosong (systemd dan firewall tiruan): key palsu ditolak dan bot tidak menyala.
- `bot tutup` dan `bot cek` memakai perintah yang sudah dicoba di demo.
- Aplikasi HP di Android 11 virtual, dengan jawaban bot demo yang direkam: tersambung, kode akses, bot mati lalu pulih. Posisi baru dan
  trade selesai memakai data buatan. `bot hp` dengan Tailscale asli dicoba sampai tautan masuk
  muncul; langkah sesudah masuk baru dengan Tailscale tiruan.

- Aplikasi 1.1.0: 20 tes (layar kecil, huruf besar, tablet, gerak dikurangi, bot lama, bot baru nyala, siaran putus lalu pulih), dan
  dibaca langsung dari mesin asli mode simulasi. Paket Linux-nya dinyalakan di Ubuntu mode simulasi: semua alamat menjawab, siaran tiap detik.
  APK 1.1.0 sendiri belum dibuka di emulator (memori laptop kurang).

Belum diuji: aplikasi di HP sungguhan dan lewat Tailscale sungguhan, pemasangan di VPS sungguhan, akun asli, dompet yang benar-benar berisi $5 di bursa (baru di bursa simulasi), dan koneksi putus lama.

## Hasil simulasi $5, satu tahun
`research/trend_stop/cold_money_live.py`. Pilihan bot di data 2022-2026 yang tidak dipakai melatihnya, dengan aturan ukuran, margin, dan batas rugi di atas. Titik mulai tiap 15 hari,
jadi periodenya saling tumpang tindih dan bukan percobaan yang terpisah.

| | rugi maks 10% (dipakai) | 15% | 5% |
|---|---|---|---|
| saldo akhir buruk / tengah / bagus | $3,62 / $6,64 / $11,17 | $2,68 / $8,16 / $15,78 | $4,08 / $5,05 / $6,75 |
| sempat 2x | 26% | 53% | 0% |
| berakhir rugi | 22% | 26% | 47% |
| tinggal di bawah separuh | 3% | 8% | 0% |
| berhenti seterusnya | 0% | 6% | 0% |

Aturan lama pemilik (0,75% per trade, berhenti di 3/7/15%) tidak bisa dipakai di $5: tidak ada satu pun pilihan yang muat. Mulai sekitar
$100 aturan itu jalan lagi (setahun dari $100: $98,67 / $106,99 / $115,55, tidak pernah terkunci). Ganti `min_order_risk_pct` ke 0 dan
batas lainnya ke angka lama kalau saldonya sudah sebesar itu.

"Buruk" dan "bagus" = 10% hasil terbawah dan teratas. Hasil asli bisa lebih buruk: keunggulannya kecil dan belum terbukti dengan uang
asli. Biaya VPS tidak dihitung, dan biaya sebulan bisa melebihi isi akun.
