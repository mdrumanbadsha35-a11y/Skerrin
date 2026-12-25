"""The README's short film, and the picture shown with links to the page.

    python scripts/film.py        (needs Pillow and numpy; takes a minute or two)

Like pictures.py: tests called `film_...` draw each moment with the app's own
code and made-up content; this moves them over a made-up wallpaper, with the
numbers the app itself moves by (`render/island.rs`, `app.rs`). It writes
docs/pictures/film.webp (the README) and link.png, and with ffmpeg on the PATH
also dist/film.mp4 to share.
"""
import functools
import math
import os
import shutil
import subprocess
import tempfile
from concurrent.futures import ProcessPoolExecutor

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

from pictures import OUT, ROOT, S, TINT, Drawn, draw, floating, hanging, put, wallpaper

W, H = 1120, 640  # DIP
FPS = 50
WIDE = 1000  # the film's width in the README, in pixels
OPEN, POPUP, CLOSED = (536, 260, 28, 14), (400, 114, 28, 14), (160, 30, 15, 8)  # width, height, radius, shoulder
DOCK_UP = 8
MESSAGE_IN = 9  # DIP the words of a message come down (`MESSAGE_IN_DIP`)
FONT, BOLD = "segoeui.ttf", "seguisb.ttf"

# When things happen (s).
POINT, SEARCH_AT, LOOK = 0.9, 2.5, 3.1
CALENDAR_AT, TYPE, SET = 5.0, 5.4, 7.1
WIDGETS_AT, WALLPAPERS_AT, CONTROLS_AT = 8.1, 9.1, 10.1
DRAG, DROP, LEAVE = 11.4, 12.7, 13.9
REMIND, ANSWER, SAID = 14.7, 16.2, 17.4
ALONG, AT_START = 18.1, 20.1
START, WHEEL, FIND, START_GONE = 20.4, 21.3, 22.5, 24.7
END, STOP = 25.0, 27.4
SHELF_AT = DRAG + 0.5
KEY = 0.19  # from letter to letter while searching
CAPTIONS = [
    (POINT + 0.2, SEARCH_AT, "Point at the island. It opens."),
    (SEARCH_AT + 0.1, CALENDAR_AT, "Find apps, files and settings as you type"),
    (CALENDAR_AT + 0.1, WIDGETS_AT, "Write a reminder in your own words"),
    (WIDGETS_AT + 0.1, DRAG - 0.1, "Ultra-smooth, at your screen's own speed"),
    (DRAG, LEAVE, "Drop files on it, take them out anywhere"),
    (REMIND + 0.1, SAID, "Answer right where it pops up"),
    (SAID + 0.4, START, "A glass dock for your apps"),
    (START + 0.1, FIND - 0.1, "A Start menu of its own"),
    (FIND, START_GONE, "Type, and it has found it"),
]
# The tabs shown: when, the picture (its number is added), its place in the row.
TABS = [
    (0, "film-music", 0), (SEARCH_AT, "film-search", 1), (CALENDAR_AT, "film-calendar", 3), (WIDGETS_AT, "tab-widgets", 6), (WALLPAPERS_AT, "tab-wallpapers", 7),
    (CONTROLS_AT, "tab-controls", 14), (SHELF_AT, "film-shelf", 9),
]


def font(name, dip):
    return ImageFont.truetype(name, round(dip * S))


def ease(t):
    t = min(1, max(0, t))
    return t * t * (3 - 2 * t)


def fade(t, a, b, ramp=0.25):
    return ease((t - a) / ramp) * ease((b - t) / ramp)


def bezier(x1, y1, x2, y2):
    """Windows' cubic Bezier easing, 0 to 1."""
    def at(k, a, b):
        return 3 * a * k * (1 - k) ** 2 + 3 * b * k * k * (1 - k) + k ** 3

    def f(x):
        if x <= 0 or x >= 1:
            return min(1.0, max(0.0, x))
        lo, hi = 0.0, 1.0
        for _ in range(24):
            mid = (lo + hi) / 2
            lo, hi = (mid, hi) if at(mid, x1, x2) < x else (lo, mid)
        return at(lo, y1, y2)
    return f


ENTER, EXIT = bezier(0.16, 1, 0.30, 1), bezier(0.40, 0, 0.20, 1)
PAGE, COME = bezier(0.33, 0, 0.67, 1), bezier(0.25, 0.1, 0.25, 1)


def spring(t, damping, period):
    """Windows' spring: 0 to 1."""
    if t <= 0:
        return 0.0
    w = 1 / period
    d = w * math.sqrt(1 - damping * damping)
    return 1 - math.exp(-damping * w * t) * (math.cos(d * t) + damping * w / d * math.sin(d * t))


def opened(t):
    return spring(t - POINT, 0.90, 0.036) - spring(t - LEAVE, 0.96, 0.032)


def popped(t):
    """A message takes twice the time (`MESSAGE_EASE`)."""
    return spring(t - REMIND, 0.90, 0.072) - spring(t - SAID, 0.96, 0.064)


# The pointer: (time, x, y) in DIP; it glides between them.
DOCK_W = 739
DOCK_X = (W - DOCK_W) / 2
ISLAND_X = (W - OPEN[0]) / 2
DOCK_Y = H - 34
START_W, START_H = 480, 538
START_X, START_Y = DOCK_X, H - DOCK_UP - 48 - 10 - START_H


def tab(i):
    return ISLAND_X + 58.2 + 29.9 * i, 21


PATH = [
    (0.0, 760, 400), (0.25, 760, 400), (POINT, W / 2, 16), (1.4, 590, 130), (SEARCH_AT - 0.6, 590, 130),
    (SEARCH_AT - 0.1, *tab(1)), (SEARCH_AT + 0.15, *tab(1)), (LOOK + 0.3, 590, 300), (CALENDAR_AT - 0.75, 590, 300),
    (CALENDAR_AT - 0.1, *tab(3)), (CALENDAR_AT + 0.2, *tab(3)), (TYPE + 0.3, ISLAND_X + 130, 262), (WIDGETS_AT - 0.75, ISLAND_X + 130, 262),
    (WIDGETS_AT - 0.1, *tab(6)), (WIDGETS_AT + 0.45, *tab(6)), (WALLPAPERS_AT - 0.1, *tab(7)), (WALLPAPERS_AT + 0.4, *tab(7)),
    (CONTROLS_AT - 0.1, *tab(14)), (CONTROLS_AT + 0.45, *tab(14)), (DRAG - 0.2, 250, 440), (DRAG, 250, 440),
    (DROP - 0.15, ISLAND_X + 160, 135), (DROP + 0.35, ISLAND_X + 160, 135), (LEAVE - 0.35, ISLAND_X + 200, 170),
    (REMIND, 640, 260), (ANSWER - 0.6, 640, 260), (ANSWER - 0.15, W / 2, 90), (ANSWER + 0.5, W / 2, 90),
    (ALONG, DOCK_X + DOCK_W * 0.68, DOCK_Y),
]
AFTER = [
    (START + 0.25, DOCK_X + DOCK_W * 0.03, DOCK_Y), (WHEEL - 0.15, START_X + 250, 330), (START_GONE - 0.3, START_X + 250, 330),
    (START_GONE + 0.25, 800, 420), (STOP - 0.1, 760, 400), (STOP, 760, 400),
]


def pointer(t):
    if ALONG <= t <= START + 0.25:  # as in film_dock
        return DOCK_X + DOCK_W * (0.68 - 0.65 * ease((t - ALONG) / (AT_START - ALONG))), DOCK_Y
    path = PATH if t < ALONG else AFTER
    for (a, ax, ay), (b, bx, by) in zip(path, path[1:]):
        if t < b:
            k = ease((t - a) / (b - a))
            return ax + (bx - ax) * k, ay + (by - ay) * k
    return path[-1][1:]


def arrow():
    n = 4
    img = Image.new("RGBA", (20 * S * n, 26 * S * n))
    p = [(x * S * n + 2 * S * n, y * S * n + 2 * S * n) for x, y in [(0, 0), (0, 16.5), (3.9, 12.9), (6.4, 18.6), (9.0, 17.5), (6.5, 11.9), (11.7, 11.7)]]
    ImageDraw.Draw(img).polygon(p, fill="white", outline="black", width=S * n)
    return img.resize((20 * S, 26 * S), Image.LANCZOS)


def photo(drawn):
    """The file being dragged: its tile on the shelf, cut out."""
    tile = drawn.crop((16 * S, 80 * S, 112 * S, 161 * S))
    card = Image.new("RGBA", tile.size, (52, 46, 74, 235))
    card.alpha_composite(tile)
    ImageDraw.Draw(card).rectangle([80 * S, 2 * S, 94 * S, 18 * S], fill=card.getpixel((76 * S, 10 * S)))  # no "x" on it yet
    card.putalpha(floating(card.width, card.height, 10 * S))
    return card


def faded(img, k):
    if k >= 0.999:
        return img
    out = img.copy()
    out.putalpha(img.getchannel("A").point(lambda v: int(v * k)))
    return out


def words(text, f):
    img = Image.new("RGBA", (W * S, 60 * S))
    at = (img.width // 2, img.height // 2)
    ImageDraw.Draw(img).text(at, text, font=f, fill=(0, 0, 0, 150), anchor="mm")
    img = img.filter(ImageFilter.GaussianBlur(5 * S))
    ImageDraw.Draw(img).text(at, text, font=f, fill="white", anchor="mm")
    return img


def letters(t, since):
    """How many of three are typed."""
    return 0 if t < since else min(3, 1 + int((t - since) / KEY))


class Film:
    def __init__(self, made):
        self.made = made
        self.back = wallpaper(W * S, H * S)
        glass = self.back.filter(ImageFilter.GaussianBlur(30 * S))
        self.glass = Image.blend(glass, Image.new("RGB", glass.size, TINT[:3]), TINT[3] / 255)
        self.arrow, self.photo = arrow(), photo(made["film-shelf-001"])
        self.texts = {text: words(text, font(BOLD, 27)) for _, _, text in CAPTIONS}

    def on_glass(self, img, shape, at, strength=1.0):
        n = 8  # a shadow is soft: it is made small
        small = Image.new("L", (img.width // n, img.height // n))
        small.paste(shape.resize((max(1, shape.width // n), max(1, shape.height // n))), (at[0] // n, at[1] // n + S))
        shadow = small.filter(ImageFilter.GaussianBlur(14 * S / n)).point(lambda v: int(v * 0.35 * strength)).resize(img.size, Image.BICUBIC)
        img.paste((0, 0, 0), mask=shadow)
        mask = Image.new("L", img.size)
        mask.paste(shape if strength >= 0.999 else shape.point(lambda v: int(v * strength)), at)
        img.paste(self.glass, mask=mask)

    def picture(self, name, t):
        if name == "film-music":
            return self.made[f"{name}-{round(t * FPS) % 70:03}"]
        if name == "film-search":
            return self.made[f"{name}-{letters(t, LOOK):03}"]
        if name == "film-calendar":
            typed = 22 if t >= SET else min(21, max(0, int((t - TYPE) / (SET - 0.35 - TYPE) * 21)))
            return self.made[f"{name}-{typed:03}"]
        if name == "film-shelf":
            return self.made[f"{name}-{int(t >= DROP):03}"]
        return self.made[name]

    def pages(self, t):
        """The open island's content: the row of tabs, and below it the page,
        which follows the one before in (`animate_panel_enter`)."""
        i = max(i for i, (at, _, _) in enumerate(TABS) if t >= at)
        at, name, place = TABS[i]
        new, dt = self.picture(name, t), t - at
        if i == 0 or dt >= 0.34:
            return new
        _, before, was = TABS[i - 1]
        old, way = self.picture(before, at - 0.001), math.copysign(1, place - was)
        row = 41 * S
        img = Image.blend(old, new, ease(dt / 0.1))
        page = Image.new("RGBA", (new.width, new.height - row))
        gone = lambda p, x, k: page.alpha_composite(shifted(faded(p.crop((0, row, p.width, p.height)), k), round(x * S)))
        if dt < 0.1:
            gone(old, -way * 22 * ENTER(dt / 0.34), 1 - PAGE(dt / 0.1))
        gone(new, way * 30 * (1 - ENTER(dt / 0.34)), COME((dt - 0.02) / 0.17))
        img.paste(page, (0, row))
        return img

    def reminder(self, t):
        i = 2 + int((t - ANSWER) * FPS) if t >= ANSWER else int(t > ANSWER - 0.2)
        return self.made[f"film-reminder-{min(59, i):03}"]

    def island(self, img, t):
        k, m = opened(t), popped(t)
        w, h, r, s = (round((a + (b - a) * k + (c - a) * m) * S) for a, b, c in zip(CLOSED, OPEN, POPUP))
        shape = hanging(w, h, r, s)
        x = (img.width - shape.width) // 2
        self.on_glass(img, shape, (x, 0))
        layer = Image.new("RGBA", shape.size)
        # What was there goes first; the new content settles down into place.
        out, come = lambda a: 1 - EXIT((t - a) / 0.07), lambda a: ENTER((t - a - 0.035) / 0.14)
        drop = lambda a: round(-3.5 * S * (1 - ENTER((t - a) / 0.165)))
        rest = (out(POINT), 0) if t < LEAVE else (come(LEAVE), drop(LEAVE))
        full = (come(POINT) * out(LEAVE), drop(POINT))
        # A message: words come down and go up, and take their time (`MESSAGE_IN_MS`).
        told = (ENTER((t - REMIND - 0.09) / 0.26) * (1 - EXIT((t - SAID) / 0.13)), round(-MESSAGE_IN * S * (1 - ENTER((t - REMIND - 0.09) / 0.26))))
        if t >= REMIND:
            rest = (1 - EXIT((t - REMIND) / 0.13) if t < SAID else ENTER((t - SAID - 0.09) / 0.26), 0)
        for picture, (k, y) in [(lambda: self.made["closed"], rest), (lambda: self.pages(min(t, LEAVE)), full), (lambda: self.reminder(t), told)]:
            if k > 0.01:
                p = faded(picture(), k)
                layer.paste(p, ((layer.width - p.width) // 2, y))
        alpha = np.minimum(np.asarray(layer.getchannel("A")), np.asarray(shape))
        layer.putalpha(Image.fromarray(alpha))
        img.paste(layer, (x, 0), layer)

    def dock(self, img, t):
        # As in film_dock: along the icons, resting on Start, and away.
        if t < ALONG:
            i, on = 0, 0.0
        elif t < START + 0.25:
            i = min(99, round((t - ALONG) / (AT_START - ALONG) * 99))
            on = min(1, i / 5)
        else:
            i = min(104, 100 + int((t - START - 0.25) * FPS))
            on = (104 - i) / 5
        drawn = self.made[f"film-dock-{i:03}"]
        h = round((48 + 10 * ease(on)) * S)  # what `Lens::swell` adds
        shape = floating(drawn.width, h, 14 * S)
        x, bottom = (img.width - drawn.width) // 2, img.height - DOCK_UP * S
        self.on_glass(img, shape, (x, bottom - h))
        img.paste(drawn, (x, bottom - drawn.height), drawn)

    def start(self, img, t):
        """It rises out of its button (`pop_start`)."""
        if not START < t < START_GONE + 0.18:
            return
        if t < START_GONE:
            k, strength = spring(t - START, 0.92, 0.038), ENTER((t - START) / 0.18)
        else:
            k = 1 - EXIT((t - START_GONE) / 0.18)
            strength = k
        drawn = self.made[f"film-start-{min(19, max(0, int((t - WHEEL) * FPS))):03}"]
        if t >= FIND:
            found = self.made[f"film-start-find-{letters(t, FIND):03}"]
            drawn = Image.blend(drawn, found, ease((t - FIND) / 0.12)) if t < FIND + 0.12 else found
        scale, down = 0.94 + 0.06 * k, 16 * (1 - k)
        if abs(scale - 1) > 0.0005:
            drawn = drawn.resize((round(drawn.width * scale), round(drawn.height * scale)), Image.BICUBIC)
        # Its bottom left corner is at the button.
        at = (round(START_X * S), round((START_Y + START_H + down) * S) - drawn.height)
        self.on_glass(img, floating(drawn.width, drawn.height, round(16 * S * scale)), at, strength)
        p = faded(drawn, strength)
        img.paste(p, at, p)

    def end(self, img, t):
        k = fade(t, END + 0.1, STOP - 0.05, 0.3)
        if k <= 0:
            return
        logo = Image.open(os.path.join(ROOT, "package", "content", "Assets", "logo.png")).convert("RGBA").resize((92 * S, 92 * S), Image.LANCZOS)
        layer = Image.new("RGBA", img.size)
        layer.paste(logo, ((img.width - logo.width) // 2, 146 * S), logo)
        layer.alpha_composite(words("Skerrin", font(BOLD, 50)), (0, 252 * S))
        layer.alpha_composite(words("Free and open source. One small download.", font(FONT, 23)), (0, 308 * S))
        layer = faded(layer, k)
        img.paste(layer, (0, 0), layer)

    def frame(self, t):
        img = self.back.copy()
        self.dock(img, t)
        self.start(img, t)
        self.island(img, t)
        for a, b, text in CAPTIONS:
            k = fade(t, a, b)
            if k > 0.01:
                p = faded(self.texts[text], k)
                # Beside the Start menu, in the middle of what it leaves free.
                x = round(((START_X + START_W + W) / 2 - W / 2) * S) if a > START else 0
                img.paste(p, (x, 330 * S), p)
        self.end(img, t)
        x, y = pointer(t)
        carried = fade(t, DRAG - 0.2, DROP + 0.1, 0.15)
        if carried > 0.01:
            card = faded(self.photo, carried)
            img.paste(card, (round((x - 70) * S), round((y - 40) * S)), card)
        img.paste(self.arrow, (round((x - 2) * S), round((y - 2) * S)), self.arrow)
        return img


def shifted(img, x):
    out = Image.new("RGBA", img.size)
    out.paste(img, (x, 0))
    return out


def link_picture(made):
    """1280x640, as GitHub asks for."""
    img = wallpaper(1280, 640)
    smaller = lambda i, k: i.resize((round(i.width * k), round(i.height * k)), Image.LANCZOS)
    d = made["tab-music"]
    shape = smaller(hanging(d.width, d.height, 28 * S, 14 * S), 0.62)
    put(img, smaller(d, 0.62), shape, ((1280 - shape.width) // 2, 0))
    d = smaller(made["dock"], 0.8)
    put(img, d, floating(d.width, d.height, 22), ((1280 - d.width) // 2, 640 - d.height - 18))
    for text, f, y in [("Skerrin", ImageFont.truetype(BOLD, 76), 404), ("A Dynamic Island and a glass dock for Windows 11", ImageFont.truetype(FONT, 33), 474)]:
        soft = Image.new("RGBA", img.size)
        ImageDraw.Draw(soft).text((640, y), text, font=f, fill=(0, 0, 0, 170), anchor="mm")
        soft = soft.filter(ImageFilter.GaussianBlur(10))
        ImageDraw.Draw(soft).text((640, y), text, font=f, fill="white", anchor="mm")
        img.paste(soft, (0, 0), soft)
    img.save(os.path.join(OUT, "link.png"), optimize=True)


@functools.cache
def film_of(folder):
    return Film(Drawn(folder))


def part(folder, frames, out):
    """Some frames, by a process of their own, as raw pixels in a file."""
    film = film_of(folder)
    with open(out, "wb") as f:
        for i in frames:
            f.write(film.frame(i / FPS).resize((WIDE, round(WIDE * H / W)), Image.LANCZOS).tobytes())
    return out


def main():
    count, size = round(STOP * FPS), (WIDE, round(WIDE * H / W))
    with tempfile.TemporaryDirectory() as d:
        draw(d, "film_music", "film_calendar", "film_shelf", "film_dock", "film_start", "film_search", "film_reminder", "picture_")
        link_picture(Drawn(d))
        # Not every core: somebody may be working on this PC.
        some = 25
        with ProcessPoolExecutor(max(1, (os.cpu_count() or 2) // 2)) as pool:
            jobs = [pool.submit(part, d, range(a, min(count, a + some)), os.path.join(d, f"part-{a}")) for a in range(0, count, some)]
            files = [j.result() for j in jobs]

        def frames():
            for name in files:
                with open(name, "rb") as f:
                    while raw := f.read(size[0] * size[1] * 3):
                        yield Image.frombytes("RGB", size, raw)

        every = frames()
        next(every).save(os.path.join(OUT, "film.webp"), save_all=True, append_images=every, duration=1000 // FPS, loop=0, quality=70, method=6)
        if shutil.which("ffmpeg"):
            os.makedirs(os.path.join(ROOT, "dist"), exist_ok=True)
            how = ["-c:v", "libx264", "-crf", "18", "-pix_fmt", "yuv420p", "-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", "-movflags", "+faststart"]
            to = subprocess.Popen(["ffmpeg", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "%dx%d" % size, "-r", str(FPS), "-i", "-", *how, os.path.join(ROOT, "dist", "film.mp4")], stdin=subprocess.PIPE)
            for f in frames():
                to.stdin.write(f.tobytes())
            to.stdin.close()
            if to.wait() != 0:
                raise SystemExit("ffmpeg failed")


if __name__ == "__main__":
    main()
