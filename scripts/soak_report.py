#!/usr/bin/env python3
"""Ringkasan hasil shadow per strategi: python scripts/soak_report.py <db>"""
import math
import sqlite3
import sys
from pathlib import Path


def main() -> int:
    if len(sys.argv) != 2 or not Path(sys.argv[1]).is_file():
        print("pakai: soak_report.py data/shadow-momentum.db")
        return 2
    uri = Path(sys.argv[1]).resolve().as_uri() + "?mode=ro"
    con = sqlite3.connect(uri, uri=True)
    rows = con.execute(
        "SELECT strategy_id, CAST(r_multiple AS REAL), CAST(funding AS REAL)"
        " FROM trades ORDER BY closed_at"
    ).fetchall()
    con.close()
    if not rows:
        print("belum ada trade virtual yang selesai")
        return 0
    groups: dict = {}
    for sid, r, funding in rows:
        groups.setdefault(sid, []).append((r, funding))
    for sid, data in sorted(groups.items(), key=lambda kv: -len(kv[1])):
        rs = [r for r, _ in data]
        n, mean = len(rs), sum(rs) / len(rs)
        cum = peak = dd = 0.0
        streak = worst = 0
        for r in rs:
            cum += r
            peak = max(peak, cum)
            dd = max(dd, peak - cum)
            streak = streak + 1 if r <= 0 else 0
            worst = max(worst, streak)
        print(f"{sid}: {n} trade, rata-rata {mean:+.3f}R, menang {sum(r > 0 for r in rs) / n:.0%},"
              f" total {cum:+.1f}R, drawdown {dd:.1f}R, rugi beruntun {worst},"
              f" funding {sum(f for _, f in data):+.2f} USDT")
        if n < 30:
            print("   terlalu sedikit untuk disimpulkan (minimal 30)")
            continue
        sd = math.sqrt(sum((r - mean) ** 2 for r in rs) / (n - 1))
        half = 1.96 * sd / math.sqrt(n)
        verdict = ("TERBUKTI UNTUNG" if mean > half else
                   "TERBUKTI RUGI" if mean < -half else "BELUM TERBUKTI")
        print(f"   rentang 95%: {mean - half:+.3f}R s/d {mean + half:+.3f}R -> {verdict}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
