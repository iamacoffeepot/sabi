#!/usr/bin/env python3
"""Split static web assets larger than 20 MiB into ordered chunks for Cloudflare Pages compatibility."""

import json
import sys
from pathlib import Path

MAX_PART_BYTES = 20 * 1024 * 1024


def split_site(site_dir: Path) -> None:
    manifest_path = site_dir / "assets/manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    assets = manifest.get("assets", {})

    for key, entry in assets.items():
        rel_path = entry.get("path")
        if not rel_path:
            continue
        file_path = site_dir / rel_path
        if not file_path.is_file():
            continue
        size = file_path.stat().st_size
        if size <= MAX_PART_BYTES:
            entry.pop("parts", None)
            continue

        data = file_path.read_bytes()
        parts = []
        offset = 0
        part_index = 0
        while offset < len(data):
            chunk = data[offset : offset + MAX_PART_BYTES]
            part_rel = f"{rel_path}.part{part_index}"
            (site_dir / part_rel).write_bytes(chunk)
            parts.append(part_rel)
            offset += len(chunk)
            part_index += 1

        file_path.unlink()
        entry["parts"] = parts
        print(f"split asset={key} bytes={size} parts={len(parts)} ({', '.join(parts)})")

    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def main() -> None:
    if len(sys.argv) != 2:
        sys.stderr.write("usage: split-web-assets.py <site-dir>\n")
        sys.exit(2)
    split_site(Path(sys.argv[1]))


if __name__ == "__main__":
    main()
