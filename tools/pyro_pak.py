#!/usr/bin/env python3
"""pyro_pak.py — Pack, verify, list, and hash Pyro plugin `.pak` (ZIP) archives.

Usage:
  pyro_pak.py pack <plugin_dir> <out.pak>
  pyro_pak.py verify <plugin.pak>
  pyro_pak.py list <plugin.pak>
  pyro_pak.py hash <plugin_dir>
"""

import hashlib
import json
import os
import re
import sys
import zipfile
from pathlib import Path

SKIP_DIRS = {".git", "saves", "save", "target", "__pycache__"}
# Root-relative paths excluded from packing (never basename-matched so e.g. engine/settings.lua is kept).
SKIP_FILES = {"settings.lua"}
STORE_EXTS = {".webp", ".png", ".jpg", ".jpeg", ".ogg", ".opus", ".mp3", ".flac"}
AUDIO_EXTS = {".wav", ".ogg", ".opus", ".mp3", ".flac"}
ART_EXTS = {".png", ".webp", ".jpg", ".jpeg", ".svg", ".ttf", ".otf"}


def classify_bucket(rel: str) -> str:
    ext = os.path.splitext(rel)[1].lower()
    if ext in AUDIO_EXTS:
        return "audio"
    if ext in ART_EXTS:
        return "art"
    return "code"


def normalize_rel(rel: str) -> str:
    norm = rel.replace("\\", "/").lstrip("./")
    if not norm or norm.startswith("/") or "\x00" in norm:
        raise ValueError(f"invalid entry path: {rel!r}")
    parts = [p for p in norm.split("/") if p and p != "."]
    if any(p == ".." for p in parts) or not parts:
        raise ValueError(f"path traversal rejected: {rel!r}")
    if len(parts[0]) == 2 and parts[0][1] == ":" and parts[0][0].isalpha():
        raise ValueError(f"drive prefix rejected: {rel!r}")
    return "/".join(parts)


def collect_files(src_dir: Path):
    items = []
    for root, dirs, files in os.walk(src_dir):
        dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS)
        for fn in sorted(files):
            full = Path(root) / fn
            rel = normalize_rel(str(full.relative_to(src_dir)))
            if rel in SKIP_FILES or rel.lower().endswith(".pak"):
                continue
            items.append((rel, full))
    items.sort(key=lambda x: x[0])
    return items


_REQ_RE = re.compile(r'\brequire\s*\(\s*["\']([A-Za-z0-9_.\-]+)["\']\s*\)')


def check_init_requires(zf: zipfile.ZipFile, name_set: set):
    """Return list of missing Lua modules directly required by init.lua (ignoring comments)."""
    if "init.lua" not in name_set:
        return []
    src = zf.read("init.lua").decode("utf-8", errors="replace")
    # Remove single-line Lua comments while preserving line structure
    cleaned = "\n".join(line.split("--", 1)[0] for line in src.splitlines())
    missing = []
    seen = set()
    for m in _REQ_RE.finditer(cleaned):
        mod = m.group(1)
        if mod in seen:
            continue
        seen.add(mod)
        mod_path = mod.replace(".", "/")
        if (mod_path + ".lua") not in name_set and (mod_path + "/init.lua") not in name_set:
            missing.append(mod)
    return missing


def cmd_pack(src: str, out: str) -> int:
    src_dir = Path(src).resolve()
    out_pak = Path(out).resolve()
    if not src_dir.is_dir():
        print(f"error: not a directory: {src_dir}", file=sys.stderr)
        return 1
    if not (src_dir / "pyro-plugin.moon").is_file():
        print(f"error: missing pyro-plugin.moon in {src_dir}", file=sys.stderr)
        return 1

    items = collect_files(src_dir)
    out_pak.parent.mkdir(parents=True, exist_ok=True)
    total_bytes = 0
    with zipfile.ZipFile(out_pak, "w") as zf:
        for rel, full in items:
            ext = os.path.splitext(rel)[1].lower()
            comp = zipfile.ZIP_STORED if ext in STORE_EXTS else zipfile.ZIP_DEFLATED
            data = full.read_bytes()
            total_bytes += len(data)
            info = zipfile.ZipInfo(rel)
            info.compress_type = comp
            info.date_time = (2026, 1, 1, 0, 0, 0)
            zf.writestr(info, data)
    print(f"OK packed {len(items)} files ({total_bytes} raw bytes) -> {out_pak}")
    return 0


def cmd_verify(pak: str) -> int:
    pak_path = Path(pak)
    if not pak_path.is_file():
        print(f"error: not a file: {pak_path}", file=sys.stderr)
        return 1
    try:
        with zipfile.ZipFile(pak_path, "r") as zf:
            names = []
            for info in zf.infolist():
                if info.is_dir():
                    continue
                norm = normalize_rel(info.filename)
                names.append(norm)
            bad = zf.testzip()
            if bad is not None:
                print(f"error: corrupt zip entry: {bad}", file=sys.stderr)
                return 1
            if "pyro-plugin.moon" not in names:
                print("error: missing pyro-plugin.moon in archive", file=sys.stderr)
                return 1
            missing = check_init_requires(zf, set(names))
            if missing:
                print(f"error: init.lua missing required module(s) in archive: {', '.join(missing)}", file=sys.stderr)
                return 1
            print(f"OK verified {len(names)} files in {pak_path} (manifest=present)")
            return 0
    except Exception as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


def cmd_list(pak: str) -> int:
    with zipfile.ZipFile(pak, "r") as zf:
        for name in sorted(i.filename for i in zf.infolist() if not i.is_dir()):
            print(name)
    return 0


def cmd_hash(src: str) -> int:
    src_dir = Path(src).resolve()
    if not src_dir.is_dir():
        print(f"error: not a directory: {src_dir}", file=sys.stderr)
        return 1
    buckets = {
        "code": hashlib.sha256(),
        "art": hashlib.sha256(),
        "audio": hashlib.sha256(),
    }
    for rel, full in collect_files(src_dir):
        data = full.read_bytes()
        h = buckets[classify_bucket(rel)]
        h.update(rel.encode("utf-8"))
        h.update(b"\x00")
        h.update(len(data).to_bytes(8, "little"))
        h.update(data)
    out = {k: v.hexdigest() for k, v in buckets.items()}
    print(json.dumps(out, indent=2, sort_keys=True))
    return 0


def main(argv) -> int:
    if len(argv) < 3:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    cmd = argv[1]
    if cmd == "pack" and len(argv) == 4:
        return cmd_pack(argv[2], argv[3])
    if cmd == "verify" and len(argv) == 3:
        return cmd_verify(argv[2])
    if cmd == "list" and len(argv) == 3:
        return cmd_list(argv[2])
    if cmd == "hash" and len(argv) == 3:
        return cmd_hash(argv[2])
    print(__doc__.strip(), file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
