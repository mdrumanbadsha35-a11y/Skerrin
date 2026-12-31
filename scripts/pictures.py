"""The README's pictures, drawn by the app's own code with made-up content.

    python scripts/pictures.py        (needs Pillow)
    python scripts/pictures.py store  (the Store's, into dist/store-pictures)
    python scripts/pictures.py art    (the Store's logos, into dist/store-art)

Tests called `picture_...` draw the tabs and the dock without a background
(and one of the setup draws its window); this puts them on glass over a made-up wallpaper, into docs/pictures.
"""
import glob
import importlib
import io
import math
import os
import re
import subprocess
import sys
import tempfile

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "docs", "pictures")
TINT = (0x1C, 0x1C, 0x1E, 0x80)  # the glass theme
S = 2  # pixels to a DIP
TABS = ["ai", "calendar", "clipboard", "controls", "music", "notes", "notifications", "screentime", "search", "shelf", "taskmgr", "todo", "tools", "wallpapers", "widgets"]
STORE = ["music", "search", "start", "controls", "calendar", "clipboard", "notifications", "widgets", "tools", "screentime"]


def wallpaper(w, h):
    """Soft evening hills."""
    n = 4  # drawn small: it is smooth, and the hills are drawn after
    sky = Image.new("RGB", (w // n, h // n))
    px = sky.load()
    for y in range(h // n):
        for x in range(w // n):
            u, v = x * n / w, y * n / h
            t = min(1, v * 1.25)
            glow = max(0, 1 - math.hypot(u - 0.72, (v - 0.55) * 0.8) * 1.9) ** 2
            px[x, y] = tuple(int(min(255, a + (b - a) * t + g * glow)) for a, b, g in zip((44, 38, 110), (214, 120, 140), (90, 100, 60)))
    img = sky.resize((w, h), Image.BICUBIC)
    for i, c in enumerate([(128, 74, 128), (86, 52, 110), (52, 36, 84), (28, 22, 54)]):
        hill = Image.new("L", (w, h), 0)
        top = [(x, h * (0.6 + 0.1 * i + 0.05 * math.sin(x / w * (5 + i * 1.7) + i * 2.1) + 0.015 * math.sin(x / w * 17 + i))) for x in range(0, w + 8, 8)]
        ImageDraw.Draw(hill).polygon(top + [(w, h), (0, h)], fill=255)
        img.paste(c, mask=hill)
    return img


def floating(w, h, r):
    big = Image.new("L", (w * 2, h * 2), 0)
    ImageDraw.Draw(big).rounded_rectangle([0, 0, w * 2 - 1, h * 2 - 1], r * 2, fill=255)
    return big.resize((w, h), Image.LANCZOS)


def hanging(w, h, r, shoulder):
    """Round below; above, it runs out into the edge of the screen."""
    full = Image.new("L", ((w + 2 * shoulder) * 2, h * 2), 0)
    d = ImageDraw.Draw(full)
    s = shoulder * 2
    d.rounded_rectangle([s, -r * 4, s + w * 2 - 1, h * 2 - 1], r * 2, fill=255)
    for x0, x1, cx in [(0, s, 0), (s + w * 2, 2 * s + w * 2, 2 * s + w * 2)]:
        d.rectangle([x0, 0, x1, s], fill=255)
        d.ellipse([cx - s, 0, cx + s, 2 * s], fill=0)
    d.rectangle([s, 0, s + w * 2 - 1, s * 2], fill=255)
    return full.resize((w + 2 * shoulder, h), Image.LANCZOS)


def put(img, drawn, shape, at):
    """Glass in `shape` at `at`, with what was drawn in its middle."""
    mask = Image.new("L", img.size, 0)
    mask.paste(shape, at)
    shadow = ImageChops.offset(mask, 0, 8 * S).filter(ImageFilter.GaussianBlur(14 * S)).point(lambda v: int(v * 0.35))
    img.paste((0, 0, 0), mask=ImageChops.subtract(shadow, mask))
    glass = img.filter(ImageFilter.GaussianBlur(30 * S))
    glass = Image.blend(glass, Image.new("RGB", img.size, TINT[:3]), TINT[3] / 255)
    img.paste(glass, mask=mask)
    img.paste(drawn, (at[0] + (shape.width - drawn.width) // 2, at[1] + (shape.height - drawn.height) // 2), drawn)


def draw(folder, *tests):
    """Has the app's tests draw into `folder`. Not those that change the language,
    as the Settings window's do: the others would come out half translated."""
    how = ["cargo", "test", "--quiet", "--", *tests, "--include-ignored", "--skip", "settings::", "--skip", "other_languages"]
    subprocess.run(how, cwd=ROOT, env={**os.environ, "NP_SHOTS": folder}, check=True)


class Drawn:
    """The pictures in a folder by name, each read when it is asked for."""

    def __init__(self, folder):
        self.files, self.last = {}, {}
        for f in glob.glob(os.path.join(folder, "*.raw")):
            name, w, h = re.fullmatch(r"(.+)-(\d+)x(\d+)\.raw", os.path.basename(f)).groups()
            self.files[name] = (f, (int(w), int(h)))

    def __iter__(self):
        return iter(self.files)

    def __getitem__(self, name):
        if name not in self.last:
            if len(self.last) > 40:
                self.last.pop(next(iter(self.last)))
            f, size = self.files[name]
            with open(f, "rb") as raw:
                self.last[name] = Image.frombytes("RGBa", size, raw.read(), "raw", "BGRa").convert("RGBA")
        return self.last[name].copy()


def island(img, d):
    shape = hanging(d.width, d.height, 28 * S, 14 * S)
    put(img, d, shape, ((img.width - shape.width) // 2, 0))


def bottom(img, d):
    put(img, d, floating(d.width, d.height, 14 * S), ((img.width - d.width) // 2, img.height - d.height - 8 * S))


def store():
    """Whole screens: the Store wants at least 1366 x 768. The dock is off at
    first, so it is only in the first one and with its Start menu."""
    out = os.path.join(ROOT, "dist", "store-pictures")
    os.makedirs(out, exist_ok=True)
    back = wallpaper(960 * S, 540 * S)
    for old in glob.glob(os.path.join(out, "*.png")):
        os.remove(old)
    with tempfile.TemporaryDirectory() as d:
        draw(d, "picture_", "film_search", "film_start")
        made = Drawn(d)
        for i, name in enumerate(STORE, 1):
            if name == "start":  # higher than the others: it needs the room
                img = wallpaper(1120 * S, 630 * S)
                bottom(img, made["dock"])
                for of, x in [("film-start-000", 60), ("film-start-find-003", 580)]:
                    d = made[of]
                    put(img, d, floating(d.width, d.height, 16 * S), (x * S, img.height - d.height - 66 * S))
                img = img.resize(back.size, Image.LANCZOS)
            else:
                img = back.copy()
                island(img, made["film-search-003" if name == "search" else "tab-" + name])
                if i == 1:
                    bottom(img, made["dock"])
            img.save(os.path.join(out, f"{i:02}-{name}.png"), optimize=True)


def art():
    """The Store's logos: a poster, a square, tiles, and a wide one that must
    not have the name in it."""
    out = os.path.join(ROOT, "dist", "store-art")
    os.makedirs(out, exist_ok=True)
    save = lambda img, name: img.save(os.path.join(out, name + ".png"), optimize=True)
    make = importlib.import_module("make-icon")
    logo = lambda size: Image.open(io.BytesIO(make.png(make.draw(size)))).convert("RGBA")
    large = logo(880)

    def words(img, text, name, size, y):
        f = ImageFont.truetype(name, size)
        soft = Image.new("RGBA", img.size)
        at = (img.width // 2, y)
        ImageDraw.Draw(soft).text(at, text, font=f, fill=(0, 0, 0, 150), anchor="mm")
        soft = soft.filter(ImageFilter.GaussianBlur(16))
        ImageDraw.Draw(soft).text(at, text, font=f, fill="white", anchor="mm")
        img.paste(soft, (0, 0), soft)

    # The Store may write over the lowest quarter: nothing is there.
    for name, (w, h), y in [("poster-1440x2160", (1440, 2160), 360), ("box-2160x2160", (2160, 2160), 300)]:
        img = wallpaper(w, h)
        img.paste(large, ((w - large.width) // 2, y), large)
        words(img, "Skerrin", "seguisb.ttf", 220, y + 1040)
        words(img, "An island and a glass dock", "segoeui.ttf", 84, y + 1215)
        save(img, name)
    for size in (300, 150, 71):
        save(logo(size), f"tile-{size}x{size}")
    with tempfile.TemporaryDirectory() as d:
        draw(d, "picture_music", "picture_dock")
        made = Drawn(d)
        img = wallpaper(960 * S, 540 * S)
        island(img, made["tab-music"])
        bottom(img, made["dock"])
        save(img, "hero-1920x1080")


def main():
    os.makedirs(OUT, exist_ok=True)
    with tempfile.TemporaryDirectory() as d:
        draw(d, "picture_", "each_page_offers", "film_start", "film_search", "film_reminder")
        pictures(Drawn(d))


def pictures(made):
    save = lambda img, name: img.save(os.path.join(OUT, name + ".png"), optimize=True)
    dock = lambda img: bottom(img, made["dock"])

    whole = wallpaper(1100 * S, 560 * S)
    island(whole, made["tab-music"])
    dock(whole)
    save(whole.resize((1650, 840), Image.LANCZOS), "desktop")

    back = wallpaper(1100 * S, 560 * S)
    for name in made:
        if name[4:] in TABS and name.startswith("tab-"):
            img = back.crop((230 * S, 60 * S, 870 * S, 360 * S))
            island(img, made[name])
            save(img.resize((960, 450), Image.LANCZOS), name[4:])
    # Search with something found, not as it waits.
    for name, of in [("search", "film-search-003"), ("search-sum", "tab-search-sum"), ("reminder", "film-reminder-001")]:
        img = back.crop((230 * S, 60 * S, 870 * S, (210 if name == "reminder" else 360) * S))
        island(img, made[of])
        save(img.resize((960, 225 if name == "reminder" else 450), Image.LANCZOS), name)

    d = made["setup-install"]
    d.putalpha(floating(d.width, d.height, 8 * S))
    save(d, "setup")

    strip = back.crop((230 * S, 60 * S, 870 * S, 130 * S))
    d = made["closed"]
    shape = hanging(d.width, d.height, 15 * S, 8 * S)
    put(strip, d, shape, ((strip.width - shape.width) // 2, 0))
    save(strip.resize((960, 105), Image.LANCZOS), "closed")

    strip = back.crop((150 * S, 490 * S, 950 * S, 560 * S))
    dock(strip)
    save(strip.resize((1200, 105), Image.LANCZOS), "dock")

    # Start as it opens, and beside it with something typed.
    menu = wallpaper(1100 * S, 640 * S)
    dock(menu)
    for of, x in [("film-start-000", 50), ("film-start-find-003", 570)]:
        d = made[of]
        put(menu, d, floating(d.width, d.height, 16 * S), (x * S, menu.height - d.height - 66 * S))
    save(menu.resize((1375, 800), Image.LANCZOS), "start")


if __name__ == "__main__":
    {"store": store, "art": art}.get("".join(sys.argv[1:]), main)()
