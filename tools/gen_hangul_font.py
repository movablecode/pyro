#!/usr/bin/env python3
"""Generate 16x16 1bpp Hangul bitmap atlas (KS X 1001, 2,350 syllables).

Binary format (`assets/fonts/hangul16.bin`):
  Header (8 bytes):
    magic:  b"H16\\0" (4 bytes)
    count:  u32 LE     (4 bytes)
  Entries (count * 36 bytes, sorted ascending by Unicode codepoint):
    codepoint: u32 LE   (4 bytes)
    bitmap:    [u8; 32] (16 rows * 2 bytes/row, MSB-first)
               bit (col, row) is (bitmap[row*2 + col//8] & (0x80 >> (col%8))) != 0
"""

from pathlib import Path
import struct
import sys

from PIL import Image, ImageDraw, ImageFont

FONT_CANDIDATES = [
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
]

MAGIC = b"H16\x00"
GLYPH_W = 16
GLYPH_H = 16
FONT_SIZE = 15
THRESHOLD = 104
OUT_PATH = Path(__file__).resolve().parent.parent / "assets" / "fonts" / "hangul16.bin"


def find_korean_font():
    for path in FONT_CANDIDATES:
        p = Path(path)
        if not p.exists():
            continue
        for idx in range(10):
            try:
                f = ImageFont.truetype(str(p), FONT_SIZE, index=idx)
                name, style = f.getname()
                if "KR" in name or "Korean" in name:
                    print(f"Using font: {p} index={idx} ({name} {style})")
                    return f
            except Exception:
                break
        # Fallback to index 0 if TTC name check didn't match
        return ImageFont.truetype(str(p), FONT_SIZE, index=0)
    raise RuntimeError("No Noto Sans CJK font found in FONT_CANDIDATES")


def collect_ksx1001_hangul():
    chars = []
    for lead in range(0xB0, 0xC9):
        for trail in range(0xA1, 0xFF):
            raw = bytes([lead, trail])
            try:
                ch = raw.decode("euc-kr")
            except UnicodeDecodeError:
                continue
            if len(ch) == 1 and 0xAC00 <= ord(ch) <= 0xD7A3:
                chars.append(ord(ch))
    chars = sorted(set(chars))
    return chars


def render_glyph_1bpp(font, ch):
    img = Image.new("L", (GLYPH_W, GLYPH_H), 0)
    draw = ImageDraw.Draw(img)
    bbox = draw.textbbox((0, 0), ch, font=font)
    gw = bbox[2] - bbox[0]
    gh = bbox[3] - bbox[1]
    ox = (GLYPH_W - gw) // 2 - bbox[0]
    oy = (GLYPH_H - gh) // 2 - bbox[1]
    draw.text((ox, oy), ch, fill=255, font=font)

    bitmap = bytearray(32)
    pixels = img.load()
    set_bits = 0
    for row in range(GLYPH_H):
        for col in range(GLYPH_W):
            if pixels[col, row] >= THRESHOLD:
                bitmap[row * 2 + (col // 8)] |= 0x80 >> (col % 8)
                set_bits += 1
    return bytes(bitmap), set_bits


def preview_glyph(ch, bitmap):
    print(f"--- '{ch}' (U+{ord(ch):04X}) ---")
    for row in range(GLYPH_H):
        line = ""
        for col in range(GLYPH_W):
            on = (bitmap[row * 2 + (col // 8)] & (0x80 >> (col % 8))) != 0
            line += "#" if on else "."
        print(line)


def main():
    font = find_korean_font()
    codepoints = collect_ksx1001_hangul()
    if len(codepoints) != 2350:
        print(f"WARNING: expected 2350 KS X 1001 Hangul syllables, got {len(codepoints)}", file=sys.stderr)

    OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    buf = bytearray()
    buf.extend(MAGIC)
    buf.extend(struct.pack("<I", len(codepoints)))

    samples = {}
    empty_count = 0
    for cp in codepoints:
        ch = chr(cp)
        bm, bits = render_glyph_1bpp(font, ch)
        if bits == 0:
            empty_count += 1
        buf.extend(struct.pack("<I", cp))
        buf.extend(bm)
        if ch in ("가", "삼", "국", "지"):
            samples[ch] = (bm, bits)

    OUT_PATH.write_bytes(buf)
    size = len(buf)
    print(f"Wrote {OUT_PATH}: {len(codepoints)} glyphs, {size} bytes ({size/1024:.1f} KB), empty={empty_count}")
    assert size <= 100 * 1024, f"atlas exceeds 100 KB: {size}"
    assert empty_count == 0, f"found {empty_count} empty glyphs"
    for ch in ("가", "삼", "국", "지"):
        assert ch in samples and samples[ch][1] > 0, f"missing/empty sample {ch}"
        preview_glyph(ch, samples[ch][0])


if __name__ == "__main__":
    main()
