#!/usr/bin/env bash
# Builds both programs, puts them with version.json into site/ (served by Cloudflare Pages) and rebuilds the website.
# Usage: ./release.sh "what changed, in plain language"
# Needs: rustup target x86_64-pc-windows-gnu, mingw-w64, cargo-zigbuild + zig, Python with fonttools, brotli and Pillow.
set -euo pipefail
cd "$(dirname "$0")"
cargo test --quiet
cargo build --release --target x86_64-pc-windows-gnu
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.31
VER=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
cp target/x86_64-pc-windows-gnu/release/FloppaTaskManager.exe site/FloppaTaskManager.exe
cp target/x86_64-unknown-linux-gnu/release/FloppaTaskManager site/floppa-task-manager-linux-x86_64
python3 - "$VER" "${1:-}" "$(TZ=Europe/Berlin date +%F)" <<'PY'
import json, sys, os, hashlib
v, notes, date = sys.argv[1:4]
h = lambda f: hashlib.sha256(open("site/" + f, "rb").read()).hexdigest()
w, l = "FloppaTaskManager.exe", "floppa-task-manager-linux-x86_64"
json.dump({"version": v, "notes": notes, "date": date, "windows": {"file": w, "sha256": h(w)}, "linux": {"file": l, "sha256": h(l)}},
          open("site/version.json", "w"), indent=2)
p = "site/changelog.json"
log = [e for e in (json.load(open(p)) if os.path.exists(p) else []) if e.get("version") != v]
log.insert(0, {"version": v, "date": date, "notes": notes})
json.dump(log, open(p, "w"), indent=1, ensure_ascii=False)
PY
python3 tools/build_site.py
