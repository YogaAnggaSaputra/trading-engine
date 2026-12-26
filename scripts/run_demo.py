#!/usr/bin/env python3
"""Runs the bot on Binance Demo Trading (virtual money) with config/demo-momentum.toml.

    python scripts/run_demo.py <trading-engine-daemon executable> [log file]

Reads the demo key from %USERPROFILE%\\binance-demo.txt (line 1 API key, line 2 secret) and hands
it to the bot through its environment only; it is never printed. Refuses any other exchange address.
"""
import os, pathlib, re, secrets, subprocess, sys, tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
CONFIG = ROOT / "config" / "demo-momentum.toml"

def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    ex = tomllib.loads(CONFIG.read_text(encoding="utf-8"))["exchange"]
    if not ex["testnet"] or ex["testnet_rest_base_url"] != "https://demo-fapi.binance.com":
        print("config bukan bursa demo, dibatalkan")
        return 1
    lines = (pathlib.Path.home() / "binance-demo.txt").read_text(encoding="utf-8-sig").splitlines()
    words = [m.group() for m in (re.search(r"[A-Za-z0-9]{32,}", l) for l in lines) if m]
    if len(words) != 2:
        print("isi file key harus 2 baris: baris 1 API key, baris 2 secret key")
        return 1
    env = dict(os.environ, BINANCE_FUTURES_API_KEY=words[0], BINANCE_FUTURES_API_SECRET=words[1],
               MUSE_API_BEARER_TOKEN=secrets.token_hex(32), MUSE_API_HMAC_SECRET=secrets.token_hex(32))
    out = open(sys.argv[2], "ab") if len(sys.argv) > 2 else None
    bot = subprocess.Popen([sys.argv[1], "--config", str(CONFIG)], cwd=ROOT, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out)
    try:
        return bot.wait()
    except KeyboardInterrupt:
        return bot.wait()

if __name__ == "__main__":
    sys.exit(main())
