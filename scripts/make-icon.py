# Draws the app icon: a small glowing island floating over a curve of water.
# Writes res/skerrin.ico (every size Windows asks for, each drawn on its own so
# small ones stay crisp) and the packages' logos. Plain Python, no packages.
#
#   python scripts/make-icon.py
import math
import os
import struct
import sys
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]

SKY_TOP, SKY_LOW = (13, 27, 62), (22, 84, 128)
WATER_TOP, WATER_LOW = (72, 232, 216), (18, 120, 170)
PILL_TOP, PILL_LOW = (255, 255, 255), (206, 246, 255)
GLOW = (120, 236, 255)


def mix(a, b, t):
    t = min(1.0, max(0.0, t))
    return tuple(x + (y - x) * t for x, y in zip(a, b))


def box(x, y, cx, cy, hw, hh, r):
    """How far (x, y) is outside a rounded box; below 0 inside."""
    dx, dy = abs(x - cx) - hw + r, abs(y - cy) - hh + r
    return math.hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0) - r


def colour(x, y, small):
    """The picture at (x, y), both 0 to 1, or None outside the tile."""
    pad = 0.0 if small else 0.06
    half = 0.5 - pad
    if box(x, y, 0.5, 0.5, half, half, half * 0.48) > 0:
        return None
    c = mix(SKY_TOP, SKY_LOW, y / 0.75)
    # The water: a shallow arch, highest in the middle.
    d = x - 0.5
    line = (0.70 if small else 0.685) + 0.42 * d * d
    if y > line:
        c = mix(WATER_TOP, WATER_LOW, (y - line) / 0.27)
        if not small:
            # What the island throws onto it, broken into two strokes.
            for at, w in ((0.775, 0.15), (0.845, 0.085)):
                far = box(x, y, 0.5, at, w, 0.0145, 0.0145)
                if far < 0:
                    c = mix(c, (255, 255, 255), 0.62)
    # The island and its light.
    hw, hh = (0.30, 0.115) if small else (0.262, 0.092)
    cy = 0.42 if small else 0.43
    far = box(x, y, 0.5, cy, hw, hh, hh)
    if far < 0:
        return mix(PILL_TOP, PILL_LOW, (y - cy + hh) / (2 * hh))
    c = mix(c, GLOW, 0.62 * math.exp(-far / (0.045 if small else 0.062)))
    # Glass: a soft shine over the top.
    return mix(c, (255, 255, 255), max(0.0, 0.13 * (1 - y / 0.4)))


def draw(size):
    """RGBA rows of the icon, `size` square."""
    n = 8 if size <= 48 else 4 if size <= 150 else 3
    small = size <= 24
    rows = []
    for py in range(size):
        row = bytearray()
        for px in range(size):
            r = g = b = hits = 0
            for sy in range(n):
                for sx in range(n):
                    c = colour((px + (sx + 0.5) / n) / size, (py + (sy + 0.5) / n) / size, small)
                    if c:
                        r, g, b, hits = r + c[0], g + c[1], b + c[2], hits + 1
            row += bytes((round(r / hits), round(g / hits), round(b / hits), round(255 * hits / n / n))) if hits else bytes(4)
        rows.append(bytes(row))
    return rows


def png(rows):
    size = len(rows)
    part = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    head = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", head) + part(b"IDAT", zlib.compress(b"".join(b"\0" + r for r in rows), 9)) + part(b"IEND", b"")


def ico(pictures):
    at, heads = 6 + 16 * len(pictures), b""
    for size, data in pictures:
        heads += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), at)
        at += len(data)
    return struct.pack("<HHH", 0, 1, len(pictures)) + heads + b"".join(d for _, d in pictures)


def main():
    kept = {}

    def logo(size):
        if size not in kept:
            kept[size] = png(draw(size))
        return kept[size]

    def save(data, *path):
        file = os.path.join(ROOT, *path)
        os.makedirs(os.path.dirname(file), exist_ok=True)
        with open(file, "wb") as f:
            f.write(data)

    if len(sys.argv) > 1:
        # Only to look at: python make-icon.py out.png 256
        with open(sys.argv[1], "wb") as f:
            f.write(logo(int(sys.argv[2])))
        return
    save(ico([(s, logo(s)) for s in ICO_SIZES]), "res", "skerrin.ico")
    save(logo(150), "package", "content", "Assets", "logo.png")
    save(logo(256), "package", "content", "Assets", "logo44.png")
    # The Microsoft Store package's logos, each at the sizes Windows asks for.
    store = ("package", "store", "Assets")
    for name, size in [("StoreLogo", 50), ("Square44x44Logo", 44), ("Square150x150Logo", 150)]:
        for scale in (100, 200):
            save(logo(size * scale // 100), *store, f"{name}.scale-{scale}.png")
    for size in (16, 20, 24, 32, 40, 48, 64, 256):
        for kind in ("", "_altform-unplated", "_altform-lightunplated"):
            save(logo(size), *store, f"Square44x44Logo.targetsize-{size}{kind}.png")
    print("icon written:", ICO_SIZES)


if __name__ == "__main__":
    main()
