#!/usr/bin/env python3
"""Batch audio encoder for pyro plugins (Python soundfile / libsndfile backend).

Channel presets can be customized via JSON config (--config) or CLI flags so
audio quality (bitrate, channels, sample rate, codec) can be raised later with
zero code changes.

Defaults (matching the pyro Opus spec):
  - voice:   Opus 24 kHz mono, compression_level=0.95 (~17 kbps), peak -1.0 dBFS
  - music:   Opus 24 kHz mono, compression_level=0.93 (~24 kbps)
  - ambient: Opus 24 kHz mono, compression_level=0.93 (~24 kbps)
  - sfx:     WAV PCM16 mono (keep original sample rate if 0)
"""
from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
from typing import Any

import numpy as np
import soundfile as sf

DEFAULT_PRESETS: dict[str, dict[str, Any]] = {
    "voice": {
        "format": "OGG",
        "subtype": "OPUS",
        "ext": ".opus",
        "sample_rate": 24000,
        "channels": 1,
        "compression_level": 0.95,
        "normalize_peak_db": -1.0,
    },
    "music": {
        "format": "OGG",
        "subtype": "OPUS",
        "ext": ".opus",
        "sample_rate": 24000,
        "channels": 1,
        "compression_level": 0.93,
        "normalize_peak_db": None,
    },
    "ambient": {
        "format": "OGG",
        "subtype": "OPUS",
        "ext": ".opus",
        "sample_rate": 24000,
        "channels": 1,
        "compression_level": 0.93,
        "normalize_peak_db": None,
    },
    "sfx": {
        "format": "WAV",
        "subtype": "PCM_16",
        "ext": ".wav",
        "sample_rate": 0,  # 0 = preserve input sample rate
        "channels": 1,
        "compression_level": None,
        "normalize_peak_db": None,
    },
}

INPUT_EXTS = {".wav", ".flac", ".ogg", ".opus"}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


def to_channels(data: np.ndarray, target_ch: int) -> np.ndarray:
    if data.ndim == 1:
        if target_ch == 1:
            return data.astype(np.float32)
        return np.stack([data, data], axis=1).astype(np.float32)
    if target_ch == 1:
        return data.mean(axis=1).astype(np.float32)
    if data.shape[1] == target_ch:
        return data.astype(np.float32)
    if data.shape[1] > target_ch:
        return data[:, :target_ch].astype(np.float32)
    return np.repeat(data[:, :1], target_ch, axis=1).astype(np.float32)


def resample_linear(data: np.ndarray, src_sr: int, dst_sr: int) -> np.ndarray:
    if dst_sr <= 0 or src_sr == dst_sr or data.shape[0] == 0:
        return data
    ratio = src_sr / dst_sr
    dst_len = max(1, int(round(data.shape[0] / ratio)))
    src_x = np.arange(data.shape[0], dtype=np.float64)
    dst_x = np.arange(dst_len, dtype=np.float64) * ratio
    dst_x = np.clip(dst_x, 0.0, data.shape[0] - 1)
    if data.ndim == 1:
        return np.interp(dst_x, src_x, data).astype(np.float32)
    cols = [np.interp(dst_x, src_x, data[:, c]) for c in range(data.shape[1])]
    return np.stack(cols, axis=1).astype(np.float32)


def normalize_peak(data: np.ndarray, target_db: float | None) -> np.ndarray:
    if target_db is None or data.size == 0:
        return data
    peak = float(np.max(np.abs(data)))
    if peak < 1e-6:
        return data
    target = 10.0 ** (target_db / 20.0)
    return np.clip(data * (target / peak), -1.0, 1.0).astype(np.float32)


def load_presets(config_path: str | None) -> dict[str, dict[str, Any]]:
    presets = copy.deepcopy(DEFAULT_PRESETS)
    if config_path:
        with open(config_path, "r", encoding="utf-8") as f:
            user = json.load(f)
        for ch, vals in user.items():
            if ch not in presets:
                presets[ch] = dict(vals)
            else:
                presets[ch].update(vals)
    return presets


def apply_cli_overrides(presets: dict[str, dict[str, Any]], args: argparse.Namespace) -> None:
    for ch in ("voice", "music", "ambient", "sfx"):
        cl = getattr(args, f"{ch}_compression", None)
        if cl is not None:
            presets[ch]["compression_level"] = cl
        sr = getattr(args, f"{ch}_rate", None)
        if sr is not None:
            presets[ch]["sample_rate"] = sr
        nc = getattr(args, f"{ch}_channels", None)
        if nc is not None:
            presets[ch]["channels"] = nc


def encode_file(src: Path, dst: Path, preset: dict[str, Any]) -> dict[str, Any]:
    data, sr = sf.read(str(src), dtype="float32")
    if not np.all(np.isfinite(data)):
        raise ValueError(f"non-finite samples in {src}")
    peak = float(np.max(np.abs(data))) if data.size else 0.0
    silent = peak < 1e-6

    target_ch = int(preset.get("channels", 1))
    data = to_channels(data, target_ch)

    target_sr = int(preset.get("sample_rate", 0))
    out_sr = sr if target_sr <= 0 else target_sr
    if out_sr != sr:
        data = resample_linear(data, sr, out_sr)

    data = normalize_peak(data, preset.get("normalize_peak_db"))

    dst.parent.mkdir(parents=True, exist_ok=True)
    kwargs: dict[str, Any] = {
        "format": preset["format"],
        "subtype": preset["subtype"],
    }
    if preset.get("compression_level") is not None:
        kwargs["compression_level"] = float(preset["compression_level"])
    sf.write(str(dst), data, out_sr, **kwargs)

    dur = (data.shape[0] / out_sr) if out_sr > 0 else 0.0
    size = dst.stat().st_size
    kbps = (size * 8.0 / dur / 1000.0) if dur > 0 else 0.0
    return {
        "src": str(src),
        "dst": str(dst),
        "bytes": size,
        "duration_sec": round(dur, 4),
        "kbps": round(kbps, 2),
        "sample_rate": out_sr,
        "channels": target_ch,
        "silent": silent,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Batch encode plugin audio assets for pyro.")
    parser.add_argument("input_dir", help="Input root containing voice/, music/, ambient/, sfx/")
    parser.add_argument("output_dir", help="Output root directory")
    parser.add_argument("--config", help="Optional JSON file overriding channel presets")
    parser.add_argument("--report", help="Optional path to write JSON encoding report")
    parser.add_argument("--no-cache", action="store_true", help="Disable incremental cache")
    parser.add_argument("--max-voice-mb", type=float, default=None, help="Fail if voice total exceeds MB")
    parser.add_argument("--max-music-mb", type=float, default=None, help="Fail if music total exceeds MB")

    for ch in ("voice", "music", "ambient", "sfx"):
        parser.add_argument(f"--{ch}-compression", type=float, default=None)
        parser.add_argument(f"--{ch}-rate", type=int, default=None)
        parser.add_argument(f"--{ch}-channels", type=int, default=None)

    args = parser.parse_args(argv)
    in_root = Path(args.input_dir)
    out_root = Path(args.output_dir)
    presets = load_presets(args.config)
    apply_cli_overrides(presets, args)

    cache_path = out_root / ".encode_audio_cache.json"
    cache: dict[str, Any] = {}
    if not args.no_cache and cache_path.exists():
        try:
            cache = json.loads(cache_path.read_text(encoding="utf-8"))
        except Exception:
            cache = {}

    libsndfile_ver = sf.__libsndfile_version__
    report: dict[str, Any] = {
        "libsndfile": libsndfile_ver,
        "presets": presets,
        "channels": {},
        "files": [],
        "skipped_cached": 0,
    }

    for ch, preset in presets.items():
        ch_dir = in_root / ch
        if not ch_dir.is_dir():
            continue
        ch_bytes = 0
        ch_dur = 0.0
        ch_count = 0
        for src in sorted(ch_dir.iterdir()):
            if not src.is_file() or src.suffix.lower() not in INPUT_EXTS:
                continue
            dst = out_root / ch / f"{src.stem}{preset['ext']}"
            src_hash = sha256_file(src)
            cache_key = json.dumps(
                {"hash": src_hash, "preset": preset, "libsndfile": libsndfile_ver},
                sort_keys=True,
            )
            rel_key = f"{ch}/{src.name}"
            if not args.no_cache and dst.exists() and cache.get(rel_key) == cache_key:
                size = dst.stat().st_size
                info = sf.info(str(dst))
                dur = float(info.duration)
                kbps = (size * 8.0 / dur / 1000.0) if dur > 0 else 0.0
                report["skipped_cached"] += 1
                entry = {
                    "src": str(src),
                    "dst": str(dst),
                    "bytes": size,
                    "duration_sec": round(dur, 4),
                    "kbps": round(kbps, 2),
                    "sample_rate": int(info.samplerate),
                    "channels": int(info.channels),
                    "cached": True,
                }
            else:
                entry = encode_file(src, dst, preset)
                cache[rel_key] = cache_key
            report["files"].append(entry)
            ch_bytes += entry["bytes"]
            ch_dur += entry["duration_sec"]
            ch_count += 1

        avg_kbps = (ch_bytes * 8.0 / ch_dur / 1000.0) if ch_dur > 0 else 0.0
        report["channels"][ch] = {
            "files": ch_count,
            "bytes": ch_bytes,
            "mb": round(ch_bytes / (1024 * 1024), 3),
            "duration_sec": round(ch_dur, 3),
            "avg_kbps": round(avg_kbps, 2),
        }

    out_root.mkdir(parents=True, exist_ok=True)
    if not args.no_cache:
        cache_path.write_text(json.dumps(cache, indent=2, sort_keys=True), encoding="utf-8")

    if args.report:
        Path(args.report).write_text(json.dumps(report, indent=2), encoding="utf-8")

    print(f"Encoded using libsndfile {libsndfile_ver}:")
    for ch, st in report["channels"].items():
        print(
            f"  {ch:8s}: {st['files']:4d} files  {st['mb']:7.3f} MiB  "
            f"{st['duration_sec']:7.2f}s  avg {st['avg_kbps']:5.1f} kbps"
        )
    if report["skipped_cached"]:
        print(f"  (skipped {report['skipped_cached']} unchanged cached files)")

    rc = 0
    if args.max_voice_mb is not None:
        v_mb = report["channels"].get("voice", {}).get("mb", 0.0)
        if v_mb > args.max_voice_mb:
            print(f"ERROR: voice budget exceeded ({v_mb:.3f} MiB > {args.max_voice_mb:.3f} MiB)")
            rc = 1
    if args.max_music_mb is not None:
        m_mb = report["channels"].get("music", {}).get("mb", 0.0)
        if m_mb > args.max_music_mb:
            print(f"ERROR: music budget exceeded ({m_mb:.3f} MiB > {args.max_music_mb:.3f} MiB)")
            rc = 1
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
