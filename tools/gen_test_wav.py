#!/usr/bin/env python3
"""Generate short PCM 16-bit WAV test fixtures for pyro's audio engine.

Creates mono and stereo WAV files at 22050, 44100, and 48000 Hz under
`tests/fixtures/audio/` using only the Python standard library.

Usage:
  python3 tools/gen_test_wav.py
  python3 tools/gen_test_wav.py --out-dir tests/fixtures/audio --duration 0.05
"""

import argparse
import math
from pathlib import Path
import struct
import wave

SAMPLE_RATES = (22050, 44100, 48000)
CHANNEL_SPECS = (
    ("mono", 1, (440.0,)),
    ("stereo", 2, (440.0, 660.0)),
)
AMPLITUDE = 0.5
DEFAULT_DURATION_SEC = 0.05
DEFAULT_OUT_DIR = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "audio"


def generate_pcm16_wav(
    path: Path,
    sample_rate: int,
    channels: int,
    freqs_hz: tuple[float, ...],
    duration_sec: float = DEFAULT_DURATION_SEC,
    amplitude: float = AMPLITUDE,
) -> tuple[int, int]:
    """Write a deterministic PCM 16-bit little-endian WAV file."""
    if len(freqs_hz) != channels:
        raise ValueError(f"expected {channels} frequencies, got {len(freqs_hz)}")

    num_frames = max(1, int(round(sample_rate * duration_sec)))
    peak = 32767.0 * amplitude
    samples = bytearray()
    for i in range(num_frames):
        t = i / sample_rate
        for freq in freqs_hz:
            value = int(round(peak * math.sin(2.0 * math.pi * freq * t)))
            value = max(-32768, min(32767, value))
            samples.extend(struct.pack("<h", value))

    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(channels)
        wf.setsampwidth(2)  # PCM 16-bit
        wf.setframerate(sample_rate)
        wf.writeframes(samples)

    return num_frames, path.stat().st_size


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=DEFAULT_OUT_DIR,
        help="Output directory for generated WAV fixtures",
    )
    parser.add_argument(
        "--duration",
        type=float,
        default=DEFAULT_DURATION_SEC,
        help="Duration of each WAV file in seconds (default: %(default)s)",
    )
    args = parser.parse_args()

    out_dir: Path = args.out_dir
    for label, channels, freqs in CHANNEL_SPECS:
        for rate in SAMPLE_RATES:
            wav_path = out_dir / f"{label}_{rate}.wav"
            frames, size_bytes = generate_pcm16_wav(
                wav_path,
                sample_rate=rate,
                channels=channels,
                freqs_hz=freqs,
                duration_sec=args.duration,
            )
            print(
                f"{wav_path}: pcm16 {label} ({channels}ch) {rate}Hz "
                f"{frames} frames ({size_bytes} bytes)"
            )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
