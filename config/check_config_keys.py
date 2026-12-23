#!/usr/bin/env python3
"""Config-key-read lint (Gaby v2): every key in config/*.toml* must be
read somewhere in crates/ or apps/ (field access `.key` or struct field),
or be on the documented allowlist below. Exit 1 on dead keys.
Usage: python3 config/check_config_keys.py [repo_root]
"""
import pathlib, re, sys

# Keys intentionally not read via `.key` in Rust (documented, not dead):
ALLOWLIST = {
    # read via RiskGateway limits clone / decision limits struct
    "kill_switch_enabled": "read via limits.kill_switch_enabled in risk/decision",
    # serde section fields consumed as whole-struct clones
    "name": "engine/exchange name, display + adapter selection",
}

def config_keys(root: pathlib.Path):
    keys = {}
    for f in sorted((root / "config").glob("*.toml*")):
        section = ""
        for line in f.read_text().splitlines():
            line = line.strip()
            if line.startswith("[") and line.endswith("]"):
                section = line[1:-1]
            m = re.match(r"^([a-z_][a-z0-9_]*)\s*=", line)
            if m:
                keys.setdefault(m.group(1), []).append(f"{f.name}:[{section}]")
    return keys

def main() -> int:
    root = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else pathlib.Path(__file__).resolve().parent.parent
    src = ""
    for base in ("crates", "apps"):
        for f in (root / base).rglob("*.rs"):
            src += f.read_text(errors="ignore") + "\n"
    dead = []
    for key, where in sorted(config_keys(root).items()):
        if key in ALLOWLIST:
            continue
        # read as .key, or defined+used as struct field name elsewhere
        if re.search(rf"\.{re.escape(key)}\b", src) or src.count(key) >= 3:
            continue
        dead.append((key, where))
    if dead:
        print("DEAD CONFIG KEYS (not read anywhere, not allowlisted):")
        for key, where in dead:
            print(f"  {key}  ({', '.join(where)})")
        return 1
    print(f"OK: all config keys are read or allowlisted ({len(ALLOWLIST)} allowlisted)")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
