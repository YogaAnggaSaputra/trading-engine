"""Pack the Linux build for the VPS: package_vps.py <folder with the two binaries> <out.tar.gz>. No keys inside."""
import io, pathlib, sys, tarfile
root = pathlib.Path(__file__).resolve().parent.parent
build, out = pathlib.Path(sys.argv[1]), sys.argv[2]
files = {n: build / n for n in ("trading-engine-daemon", "trading-engine-cli")}
for p in ("deployment/live-5usd/install.sh", "deployment/live-5usd/bot.sh", "config/live-5usd.toml", "scripts/backup-db.sh",
          "deployment/systemd/trading-engine.service", "deployment/systemd/trading-engine-backup.service",
          "deployment/systemd/trading-engine-backup.timer"):
    files[pathlib.Path(p).name] = root / p
with tarfile.open(out, "w:gz") as tar:
    for name, path in files.items():
        data = path.read_bytes()
        if data[:4] != b"\x7fELF":
            data = data.replace(b"\r\n", b"\n")  # a Windows checkout has CRLF, which bash and systemd reject
        info = tarfile.TarInfo("bot-live/" + name)
        info.size, info.mode = len(data), 0o755 if data[:4] == b"\x7fELF" or name.endswith(".sh") else 0o644
        tar.addfile(info, io.BytesIO(data))
print(out, round(pathlib.Path(out).stat().st_size / 1e6, 1), "MB")
