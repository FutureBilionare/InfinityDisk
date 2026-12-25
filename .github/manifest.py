"""Prepare a complete Tauri update from both platform builds."""
import json
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

version, repo = sys.argv[1:]
dist = Path("dist")
dist.mkdir()
platforms = {}
for suffix, keys in [
    ("amd64.AppImage", ["linux-x86_64", "linux-x86_64-appimage"]),
    ("amd64.deb", ["linux-x86_64-deb"]),
    ("x64-setup.exe", ["windows-x86_64", "windows-x86_64-nsis"]),
]:
    name = f"InfinityDisk_{version}_{suffix}"
    for filename in (name, name + ".sig"):
        matches = list(Path("bundles").rglob(filename))
        if len(matches) != 1 or not matches[0].stat().st_size:
            sys.exit(f"Missing, empty or duplicate artifact: {filename}")
        shutil.copyfile(matches[0], dist / filename)
    signature = (dist / (name + ".sig")).read_text().strip()
    if not signature:
        sys.exit(f"Missing signature for {name}")
    for key in keys:
        platforms[key] = {
            "signature": signature,
            "url": f"https://github.com/{repo}/releases/download/v{version}/{name}",
        }
manifest = {
    "version": version,
    "pub_date": datetime.now(timezone.utc).isoformat(),
    "platforms": platforms,
}
(dist / "latest.json").write_text(json.dumps(manifest, indent=2))
