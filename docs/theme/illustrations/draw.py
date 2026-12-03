"""Draw the docs' section illustrations as SVG, in the hod mark's brush style.

    python3 docs/theme/illustrations/draw.py

Writes install.svg next to this file: the hod (the mark itself, upright and
loaded) beside a ladder against a brick wall going up course by course, a
small stack of bricks waiting, wet mortar on top. Each brick is one flat
brush stroke: straight long edges, ragged ends where the brush lands and
lifts, a dry streak across the face. The seed keeps the drawing stable
between runs.

Ink is currentColor, so it follows the theme; bricks keep their colour in
both themes; mortar is the --hod-illo-mortar variable (theme/hod.css)."""
import math
import random
import re
from pathlib import Path

HERE = Path(__file__).parent
MARK = HERE.parent.parent / "content" / "public" / "mark-light.svg"

BRICKS = ["#9c3b26", "#a8442c", "#8f3521", "#b04e33", "#923a28", "#a03f2a"]
SOOTED = ["#5c2a1d", "#6b3122"]


def jitter(v, a):
    return v + random.uniform(-a, a)


def brick(x, y, w, h, fill):
    """One brick: a single flat brush stroke, tilted a hair."""
    tilt = math.radians(random.uniform(-1.2, 1.2))
    cx, cy = x + w / 2, y + h / 2
    r = 2.2
    pts = []
    for i in range(13):  # top edge, almost straight
        pts.append((x + r + i / 12 * (w - 2 * r), y + random.uniform(-0.5, 0.7)))
    for i in range(1, 6):  # right end, ragged where the brush lifts
        pts.append((x + w + random.uniform(-1.6, 1.0), y + i / 6 * h))
    for i in range(13):  # bottom edge
        pts.append((x + w - r - i / 12 * (w - 2 * r), y + h + random.uniform(-0.7, 0.5)))
    for i in range(1, 6):  # left end, ragged where the brush lands
        pts.append((x + random.uniform(-1.0, 1.6), y + h - i / 6 * h))
    c, s = math.cos(tilt), math.sin(tilt)
    rot = [(cx + (px - cx) * c - (py - cy) * s, cy + (px - cx) * s + (py - cy) * c) for px, py in pts]
    d = "M" + "L".join(f"{px:.1f} {py:.1f}" for px, py in rot) + "Z"
    sy = y + h * random.uniform(0.55, 0.75)
    sx0, sx1 = x + w * random.uniform(0.15, 0.35), x + w * random.uniform(0.6, 0.85)
    streak = (
        f'<path d="M{sx0:.1f} {sy:.1f} L{sx1:.1f} {sy + random.uniform(-0.6, 0.6):.1f}" '
        'stroke="rgb(0 0 0 / .14)" stroke-width="1.6" stroke-linecap="round"/>'
    )
    return f'<path d="{d}" fill="{fill}"/>' + streak


def install():
    random.seed(7)
    paths = re.findall(r'<path d="([^"]+)"', MARK.read_text())
    ink_paths, brick_paths = paths[:2], paths[2:]
    W, H = 760, 440
    out = []
    # The ground: one long stroke.
    out.append(
        f'<path d="M20 {H - 38} C200 {H - 44} 520 {H - 33} {W - 20} {H - 40}" fill="none" '
        'stroke="currentColor" stroke-width="3.2" stroke-linecap="round"/>'
    )
    # The wall, racked back on both ends: courses get shorter going up.
    bw, bh, gap = 54, 22, 5
    x0, base, courses = 330, H - 40, 11
    for c in range(courses):
        y = base - (c + 1) * (bh + gap)
        x = x0 + c * 8 + (0 if c % 2 == 0 else (bw + gap) / 2)
        right = W - 30 - c * 12
        while x + bw <= right:
            fill = random.choice(SOOTED) if random.random() < 0.12 else random.choice(BRICKS)
            out.append(brick(x, y, bw, bh, fill))
            x += bw + gap
    # Wet mortar along the top course.
    out.append(
        f'<path d="M{x0 + 120} {base - courses * (bh + gap) - 2} q30 -4 60 0 t60 0" fill="none" '
        'stroke="var(--hod-illo-mortar)" stroke-width="5" stroke-linecap="round"/>'
    )
    # The ladder, leaning on the wall.
    lx0, ly0, lx1, ly1, rail = 318, H - 40, 402, 112, 34
    for dx in (0, rail):
        out.append(
            f'<path d="M{lx0 + dx} {ly0} L{lx1 + dx} {ly1}" stroke="currentColor" '
            'stroke-width="4" stroke-linecap="round" fill="none"/>'
        )
    for i in range(1, 11):
        t = i / 11
        x, y = lx0 + (lx1 - lx0) * t, ly0 + (ly1 - ly0) * t
        out.append(
            f'<path d="M{jitter(x, 0.8):.1f} {jitter(y, 0.8):.1f} '
            f'L{jitter(x + rail, 0.8):.1f} {jitter(y - 2, 0.8):.1f}" '
            'stroke="currentColor" stroke-width="3" stroke-linecap="round"/>'
        )
    # A small stack of bricks waiting on the ground.
    for r, n in enumerate((3, 2, 1)):
        for k in range(n):
            out.append(brick(24 + k * (bw + 4) + r * 28, base - (r + 1) * (bh + 3), bw, bh, random.choice(BRICKS)))
    # The hod itself: the mark, upright and loaded.
    out.append(
        '<g transform="translate(96 118) scale(3.0)">'
        + "".join(f'<path d="{d}" fill="currentColor"/>' for d in ink_paths)
        + "".join(f'<path d="{d}" fill="{BRICKS[i % len(BRICKS)]}"/>' for i, d in enumerate(brick_paths))
        + "</g>"
    )
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 80 {W} {H - 80}">'
        "<title>A hod loaded with bricks beside a ladder against a wall being built</title>"
        + "".join(out)
        + "</svg>\n"
    )


(HERE / "install.svg").write_text(install())
print("wrote", HERE / "install.svg")
