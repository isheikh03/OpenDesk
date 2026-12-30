#!/usr/bin/env python3
"""Draws the OpenDesk icon, in every size Linux and Windows need, from one description.

Run it after changing the design:  python3 packaging/icons/make-icons.py
It needs Pillow. What it makes is kept in the repository, so building OpenDesk doesn't.
"""
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
PACKAGING = HERE.parent

# The design, on a 256 by 256 grid.
TOP, BOTTOM = (79, 143, 247), (29, 78, 216)  # the background's blue, top to bottom
WHITE = (255, 255, 255)
SCREEN = (16, 37, 99)  # what's on the screens
BACKGROUND = (8, 8, 248, 248, 56)  # left, top, right, bottom, corner radius
BACK_SCREEN = (100, 46, 220, 134, 14)  # the other computer
BACK_INSIDE = (110, 56, 210, 124, 6)
FRONT_SCREEN = (36, 92, 166, 186, 14)  # this one
FRONT_INSIDE = (47, 103, 155, 175, 6)
STAND = (89, 186, 113, 202, 0)
FOOT = (70, 200, 132, 214, 7)
# A pointer on this computer's screen, as on any desktop.
POINTER = [(0, 0), (0, 21), (5.5, 16), (9.5, 25), (13, 23.5), (9, 15), (16, 15)]
POINTER_AT, POINTER_SCALE = (88, 122), 2.1
# The other computer is shown faded, behind.
BACK_OPACITY = 0.55

PNG_SIZES = [16, 24, 32, 48, 64, 128, 256, 512]
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]


def pointer_points():
    x, y = POINTER_AT
    return [(x + px * POINTER_SCALE, y + py * POINTER_SCALE) for px, py in POINTER]


def draw(size):
    """The icon at one size, drawn large and scaled down for smooth edges."""
    big = 1024
    k = big / 256
    scaled = lambda box: [v * k for v in box[:4]]

    gradient = Image.new("RGBA", (big, big))
    paint = ImageDraw.Draw(gradient)
    for row in range(big):
        t = row / (big - 1)
        colour = tuple(round(a + (b - a) * t) for a, b in zip(TOP, BOTTOM))
        paint.line([(0, row), (big, row)], fill=colour + (255,))
    mask = Image.new("L", (big, big), 0)
    ImageDraw.Draw(mask).rounded_rectangle(scaled(BACKGROUND), BACKGROUND[4] * k, fill=255)
    icon = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    icon.paste(gradient, (0, 0), mask)

    back = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    paint = ImageDraw.Draw(back)
    paint.rounded_rectangle(scaled(BACK_SCREEN), BACK_SCREEN[4] * k, fill=WHITE + (255,))
    paint.rounded_rectangle(scaled(BACK_INSIDE), BACK_INSIDE[4] * k, fill=SCREEN + (255,))
    alpha = back.getchannel("A").point(lambda a: round(a * BACK_OPACITY))
    back.putalpha(alpha)
    icon = Image.alpha_composite(icon, back)

    paint = ImageDraw.Draw(icon)
    # A rim the colour of the background separates the front screen from the back one.
    rim = [FRONT_SCREEN[0] - 6, FRONT_SCREEN[1] - 6, FRONT_SCREEN[2] + 6, FRONT_SCREEN[3] + 6]
    paint.rounded_rectangle([v * k for v in rim], (FRONT_SCREEN[4] + 6) * k, fill=BOTTOM + (255,))
    paint.rounded_rectangle(scaled(FRONT_SCREEN), FRONT_SCREEN[4] * k, fill=WHITE + (255,))
    paint.rounded_rectangle(scaled(FRONT_INSIDE), FRONT_INSIDE[4] * k, fill=SCREEN + (255,))
    paint.rectangle(scaled(STAND), fill=WHITE + (255,))
    paint.rounded_rectangle(scaled(FOOT), FOOT[4] * k, fill=WHITE + (255,))
    paint.polygon([(x * k, y * k) for x, y in pointer_points()], fill=WHITE + (255,))
    return icon.resize((size, size), Image.LANCZOS)


def svg():
    def rect(box, fill, extra=""):
        x0, y0, x1, y1, r = box
        return (f'  <rect x="{x0}" y="{y0}" width="{x1 - x0}" height="{y1 - y0}" rx="{r}" '
                f'fill="{fill}"{extra}/>\n')

    hex_ = lambda c: "#%02x%02x%02x" % c
    rim = (FRONT_SCREEN[0] - 6, FRONT_SCREEN[1] - 6, FRONT_SCREEN[2] + 6, FRONT_SCREEN[3] + 6,
           FRONT_SCREEN[4] + 6)
    points = " ".join(f"{x:g},{y:g}" for x, y in pointer_points())
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">\n'
        '  <defs>\n'
        '    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">\n'
        f'      <stop offset="0" stop-color="{hex_(TOP)}"/>\n'
        f'      <stop offset="1" stop-color="{hex_(BOTTOM)}"/>\n'
        '    </linearGradient>\n'
        '  </defs>\n'
        + rect(BACKGROUND, "url(#bg)")
        + f'  <g opacity="{BACK_OPACITY}">\n'
        + "  " + rect(BACK_SCREEN, "#ffffff")
        + "  " + rect(BACK_INSIDE, hex_(SCREEN))
        + "  </g>\n"
        + rect(rim, hex_(BOTTOM))
        + rect(FRONT_SCREEN, "#ffffff")
        + rect(FRONT_INSIDE, hex_(SCREEN))
        + rect(STAND, "#ffffff")
        + rect(FOOT, "#ffffff")
        + f'  <polygon points="{points}" fill="#ffffff"/>\n'
        "</svg>\n"
    )


def main():
    for size in PNG_SIZES:
        draw(size).save(HERE / f"opendesk-{size}.png", optimize=True)
    largest = draw(256)
    largest.save(
        PACKAGING / "windows" / "opendesk.ico",
        sizes=[(s, s) for s in ICO_SIZES],
        append_images=[draw(s) for s in ICO_SIZES],
    )
    (PACKAGING / "opendesk.svg").write_text(svg())


if __name__ == "__main__":
    main()
