"""Pack a Christmas illustration for the Inkplate's eight-tone refresh.

Requires Pillow. Pass the original illustration as the only argument.
"""
import argparse
from pathlib import Path

from PIL import Image, ImageOps

SIZE = (640, 360)
BASE = Path(__file__).resolve().parent
BAYER = (
    (0, 8, 2, 10),
    (12, 4, 14, 6),
    (3, 11, 1, 9),
    (15, 7, 13, 5),
)


def quantize(source):
    with Image.open(source) as image:
        gray = ImageOps.fit(image.convert("L"), SIZE, Image.Resampling.LANCZOS)
    levels = bytearray()
    for i, pixel in enumerate(gray.tobytes()):
        y, x = divmod(i, SIZE[0])
        # Gentle ordered dithering preserves fine shading through eight steps.
        offset = (BAYER[y % 4][x % 4] - 7.5) * 0.04
        levels.append(max(0, min(7, round(pixel * 7 / 255 + offset))))
    return levels


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    levels = quantize(parser.parse_args().source)
    packed = bytes((left << 4) | right for left, right in zip(levels[::2], levels[1::2]))
    (BASE / "inkplate-christmas-gray.bin").write_bytes(packed)
    preview = bytes(round(level * 255 / 7) for level in levels)
    Image.frombytes("L", SIZE, preview).save(BASE / "inkplate-christmas-gray.png")


if __name__ == "__main__":
    main()
