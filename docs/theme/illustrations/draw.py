"""Draw the docs' section illustrations as SVG, in the hod mark's brush style.

    python3 docs/theme/illustrations/draw.py

Writes one SVG per section next to this file, for the section's first page:

- install.svg (Get started): the hod, the mark itself upright and loaded,
  beside a ladder against a wall going up course by course.
- pipelines.svg (Writing pipelines): an arch going up on its wooden centring,
  its plan pinned on a board beside it.
- self-hosting.svg (Self-hosting): a small brick house of your own, smoke
  from the chimney.
- reference.svg (Reference): one brick measured up, the rest stacked on a
  pallet, a folding rule on the ground.

Each brick is one flat brush stroke: straight long edges, ragged ends where
the brush lands and lifts, a dry streak across the face. Seeds keep the
drawings stable between runs.

Ink is currentColor, so it follows the theme; bricks keep their colour in
both themes; mortar and smoke are the --hod-illo-mortar variable
(theme/hod.css)."""
import math
import random
import re
from pathlib import Path

HERE = Path(__file__).parent
MARK = HERE.parent.parent / "content" / "public" / "mark-light.svg"

BRICKS = ["#9c3b26", "#a8442c", "#8f3521", "#b04e33", "#923a28", "#a03f2a"]
SOOTED = ["#5c2a1d", "#6b3122"]
W, H = 760, 440
BW, BH, GAP = 54, 22, 5  # a brick, and the mortar joint
GROUND = H - 40


def jitter(v, a):
    return v + random.uniform(-a, a)


def pick(soot=0.12):
    return random.choice(SOOTED) if random.random() < soot else random.choice(BRICKS)


def brick(x, y, w, h, fill, angle=None):
    """One brick: a single flat brush stroke. Tilted a hair, or turned to
    `angle` degrees about its centre."""
    tilt = math.radians(random.uniform(-1.2, 1.2))
    if angle is not None:
        tilt = math.radians(angle)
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
    sy = y + h * random.uniform(0.55, 0.75)
    sx0, sx1 = x + w * random.uniform(0.15, 0.35), x + w * random.uniform(0.6, 0.85)
    streak = [(sx0, sy), (sx1, sy + random.uniform(-0.6, 0.6))]
    c, s = math.cos(tilt), math.sin(tilt)

    def turn(p):
        return (cx + (p[0] - cx) * c - (p[1] - cy) * s, cy + (p[0] - cx) * s + (p[1] - cy) * c)

    d = "M" + "L".join(f"{px:.1f} {py:.1f}" for px, py in map(turn, pts)) + "Z"
    (ax, ay), (bx, by) = map(turn, streak)
    return (
        f'<path d="{d}" fill="{fill}"/>'
        f'<path d="M{ax:.1f} {ay:.1f} L{bx:.1f} {by:.1f}" '
        'stroke="rgb(0 0 0 / .14)" stroke-width="1.6" stroke-linecap="round"/>'
    )


def face(points, fill, wobble=0.6):
    """A flat brush-edged polygon: each edge cut into short steps, each step
    nudged a little, so it matches the bricks."""
    pts = []
    for (ax, ay), (bx, by) in zip(points, points[1:] + points[:1]):
        n = max(2, int(math.hypot(bx - ax, by - ay) / 9))
        for i in range(n):
            t = i / n
            pts.append((jitter(ax + (bx - ax) * t, wobble), jitter(ay + (by - ay) * t, wobble)))
    return '<path d="M' + "L".join(f"{x:.1f} {y:.1f}" for x, y in pts) + f'Z" fill="{fill}"/>'


def ink(d, width=3, colour="currentColor", extra=""):
    return (
        f'<path d="{d}" fill="none" stroke="{colour}" stroke-width="{width}" '
        f'stroke-linecap="round" stroke-linejoin="round"{extra}/>'
    )


def ground():
    return ink(f"M20 {H - 38} C200 {H - 44} 520 {H - 33} {W - 20} {H - 40}", 3.2)


def course(out, y, left, right, offset):
    """One course of bricks between left and right, cut to fit at the ends."""
    x = left - (BW + GAP) / 2 if offset else left
    while x < right:
        x0, x1 = max(x, left), min(x + BW, right)
        if x1 - x0 > 10:
            out.append(brick(x0, y, x1 - x0, BH, pick()))
        x += BW + GAP


def svg(title, body):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 80 {W} {H - 80}">'
        f"<title>{title}</title>" + "".join(body) + "</svg>\n"
    )


def install():
    random.seed(7)
    # The mark's first group is the ink, the second its bricks.
    ink_group, brick_group = re.findall(r"<g[^>]*>(.*?)</g>", MARK.read_text())
    ink_paths = re.findall(r'<path d="([^"]+)"', ink_group)
    brick_paths = re.findall(r'<path d="([^"]+)"', brick_group)
    out = [ground()]
    # The wall, racked back on both ends: courses get shorter going up.
    x0, courses = 330, 11
    for c in range(courses):
        y = GROUND - (c + 1) * (BH + GAP)
        x = x0 + c * 8 + (0 if c % 2 == 0 else (BW + GAP) / 2)
        right = W - 30 - c * 12
        while x + BW <= right:
            out.append(brick(x, y, BW, BH, pick()))
            x += BW + GAP
    # Wet mortar along the top course.
    out.append(ink(f"M{x0 + 120} {GROUND - courses * (BH + GAP) - 2} q30 -4 60 0 t60 0", 5, "var(--hod-illo-mortar)"))
    # The ladder, leaning on the wall.
    lx0, ly0, lx1, ly1, rail = 318, GROUND, 402, 112, 34
    for dx in (0, rail):
        out.append(ink(f"M{lx0 + dx} {ly0} L{lx1 + dx} {ly1}", 4))
    for i in range(1, 11):
        t = i / 11
        x, y = lx0 + (lx1 - lx0) * t, ly0 + (ly1 - ly0) * t
        out.append(
            ink(f"M{jitter(x, 0.8):.1f} {jitter(y, 0.8):.1f} L{jitter(x + rail, 0.8):.1f} {jitter(y - 2, 0.8):.1f}")
        )
    # A small stack of bricks waiting on the ground.
    for r, n in enumerate((3, 2, 1)):
        for k in range(n):
            out.append(brick(24 + k * (BW + 4) + r * 28, GROUND - (r + 1) * (BH + 3), BW, BH, random.choice(BRICKS)))
    # The hod itself: the mark, upright and loaded.
    out.append(
        '<g transform="translate(96 118) scale(3.0)">'
        + "".join(f'<path d="{d}" fill="currentColor"/>' for d in ink_paths)
        + "".join(f'<path d="{d}" fill="{BRICKS[i % len(BRICKS)]}"/>' for i, d in enumerate(brick_paths))
        + "</g>"
    )
    return svg("A hod loaded with bricks beside a ladder against a wall being built", out)


def pipelines():
    random.seed(21)
    out = [ground()]
    cx, ri, courses = 330, 88, 5
    cy = GROUND - courses * (BH + GAP)  # where the arch springs
    pier = 2 * BW + GAP
    # The piers.
    for c in range(courses):
        y = GROUND - (c + 1) * (BH + GAP)
        course(out, y, cx - ri - pier, cx - ri, c % 2)
        course(out, y, cx + ri, cx + ri + pier, c % 2)
    # The centring: the timber form the arch is laid on, propped from the
    # ground. It goes first, so the arch sits on it.
    out.append(ink(f"M{cx - ri + 2} {cy} A{ri - 2} {ri - 2} 0 0 1 {cx + ri - 2} {cy}", 3.4))
    out.append(ink(f"M{cx - ri + 2} {cy + 1} L{cx + ri - 2} {cy - 1}", 3))
    for dx in (-44, 0, 44):  # short struts inside the form
        top = cy - math.sqrt((ri - 2) ** 2 - dx**2)
        out.append(ink(f"M{cx + dx:.1f} {top:.1f} L{cx + dx * 0.6:.1f} {cy}", 2))
    for dx in (-(ri - 14), ri - 14):  # props down to the ground
        out.append(ink(f"M{cx + dx:.1f} {cy + 2} L{cx + dx + jitter(0, 2):.1f} {GROUND}", 3.6))
    # The arch: bricks on end, turned to face the centre, the crown still open.
    rm = ri + BW / 2 + 1
    n = 13
    for i in range(n):
        if i in (6, 7):
            continue  # the key bricks are next
        th = math.pi - (i + 0.5) / n * math.pi
        bx, by = cx + rm * math.cos(th), cy - rm * math.sin(th)
        out.append(brick(bx - BW / 2, by - 14, BW, 28, pick(0.08), angle=-math.degrees(th)))
    # One brick on its way to the crown, held above the gap.
    th = math.pi - 6.5 / n * math.pi
    out.append(brick(cx - BW / 2 + 40, cy - rm - 58, BW, 28, BRICKS[1], angle=-math.degrees(th) + 14))
    out.append(ink(f"M{cx + 26} {cy - rm - 22} q-8 10 -8 22", 2, extra=' stroke-dasharray="1 7"'))
    # The plan, pinned to a board on two legs: the same arch in thin lines.
    px, py, pw, ph = 600, 214, 130, 104
    out.append(ink(f"M{px + 18} {py + ph} L{px + 4} {GROUND}", 3.2))
    out.append(ink(f"M{px + pw - 18} {py + ph} L{px + pw - 4} {GROUND}", 3.2))
    out.append(
        f'<path d="M{px} {py} L{px + pw} {py + 2} L{px + pw - 1} {py + ph} L{px + 1} {py + ph - 1}Z" '
        'fill="var(--rp-c-bg-soft, #fff)" stroke="currentColor" stroke-width="2.6" stroke-linejoin="round"/>'
    )
    a, b = px + 40, px + pw - 40
    out.append(ink(f"M{a} {py + ph - 22} A{(b - a) / 2} {(b - a) / 2} 0 0 1 {b} {py + ph - 22}", 1.6))
    out.append(ink(f"M{a - 22} {py + ph - 22} L{b + 22} {py + ph - 22}", 1.6))
    out.append(ink(f"M{a - 14} {py + ph - 22} L{a - 14} {py + 40}", 1.4))
    out.append(ink(f"M{b + 14} {py + ph - 22} L{b + 14} {py + 40}", 1.4))
    out.append(ink(f"M{px + 18} {py + 18} L{px + 70} {py + 18}", 1.4))
    out.append(f'<circle cx="{px + pw / 2}" cy="{py + 6}" r="3.5" fill="{BRICKS[1]}"/>')
    return svg("An arch going up on its wooden centring, its plan pinned to a board beside it", out)


def self_hosting():
    random.seed(33)
    out = [ground()]
    left, right, courses = 210, 520, 7
    top = GROUND - courses * (BH + GAP)
    door = (330, 390, 5)  # x from, x to, courses high
    window = (430, 488, 2, 4)  # x from, x to, first and last course
    for c in range(courses):
        y = GROUND - (c + 1) * (BH + GAP)
        spans = [(left, right)]
        if c < door[2]:
            spans = [(s, e) for s, e in ((left, door[0]), (door[1], right))]
        if window[2] <= c <= window[3]:
            spans = [p for s, e in spans for p in ((s, min(e, window[0])), (max(s, window[1]), e)) if p[1] - p[0] > 10]
        for s, e in spans:
            course(out, y, s, e, c % 2)
    # The door: planks under a brush lintel, a knob.
    dy = GROUND - door[2] * (BH + GAP)
    out.append(ink(f"M{door[0] + 4} {GROUND} L{door[0] + 4} {dy + 4} L{door[1] - 4} {dy + 3} L{door[1] - 4} {GROUND}", 3))
    out.append(ink(f"M{(door[0] + door[1]) / 2} {dy + 8} L{(door[0] + door[1]) / 2 + 1} {GROUND - 4}", 1.6))
    out.append(f'<circle cx="{door[1] - 14}" cy="{GROUND - 52}" r="3" fill="currentColor"/>')
    out.append(brick(door[0] - 8, dy - 6, door[1] - door[0] + 16, 10, BRICKS[2]))
    # The window: a frame and a cross, lit from inside.
    wy0 = GROUND - (window[3] + 1) * (BH + GAP) + 4
    wy1 = GROUND - window[2] * (BH + GAP) - 4
    wx0, wx1 = window[0] + 4, window[1] - 4
    out.append(
        f'<path d="M{wx0} {wy0} L{wx1} {wy0 + 1} L{wx1} {wy1} L{wx0 + 1} {wy1}Z" fill="#e8b85c" fill-opacity=".55" '
        'stroke="currentColor" stroke-width="3" stroke-linejoin="round"/>'
    )
    out.append(ink(f"M{(wx0 + wx1) / 2} {wy0} L{(wx0 + wx1) / 2} {wy1}", 2))
    out.append(ink(f"M{wx0} {(wy0 + wy1) / 2} L{wx1} {(wy0 + wy1) / 2}", 2))
    # The roof: two long strokes and a few tile lines.
    ridge = (365, top - 74)
    out.append(ink(f"M{left - 26} {top + 4} L{ridge[0]} {ridge[1]} L{right + 26} {top + 4}", 4.2))
    out.append(ink(f"M{left - 18} {top + 2} L{right + 18} {top + 2}", 3))
    for k in range(1, 6):
        t = k / 6
        ax, ay = left - 26 + (ridge[0] - left + 26) * t, top + 4 + (ridge[1] - top - 4) * t
        bx, by = right + 26 - (right + 26 - ridge[0]) * t, ay
        if k % 2:
            out.append(ink(f"M{ax + 8:.1f} {ay:.1f} L{bx - 8:.1f} {by:.1f}", 1.4))
    # The chimney, through the roof, with smoke.
    chx = 440
    roof_at = top + 4 - (right + 26 - chx - BW) / (right + 26 - ridge[0]) * (top + 4 - ridge[1])
    for c in range(2):
        y = roof_at - (c + 1) * (BH + GAP) + 10
        course(out, y, chx, chx + BW + 14, c % 2)
    sy = roof_at - 2 * (BH + GAP) + 4
    smoke = "var(--hod-illo-mortar)"
    out.append(ink(f"M{chx + 30} {sy} c-8 -8 6 -14 4 -20 c-2 -8 14 -10 24 -6 c14 6 30 -2 46 -10", 6, smoke))
    out.append(ink(f"M{chx + 98} {sy - 30} c12 -6 26 -2 40 -8", 4, smoke))
    # A few bricks spare by the wall.
    for k in range(3):
        out.append(brick(560 + k * (BW + 4), GROUND - BH - 3, BW, BH, random.choice(BRICKS)))
    out.append(brick(588, GROUND - 2 * (BH + 3), BW, BH, random.choice(BRICKS)))
    return svg("A small brick house with smoke rising from its chimney", out)


def reference():
    random.seed(45)
    out = [ground()]
    # One brick, large, in three-quarter view, measured up: 215 x 102.5 x 65.
    bx, by, bw, bh, dx, dy = 70, 250, 250, 76, 64, -40
    out.append(face([(bx, by), (bx + dx, by + dy), (bx + bw + dx, by + dy), (bx + bw, by)], "#b9553a"))
    out.append(face([(bx + bw, by), (bx + bw + dx, by + dy), (bx + bw + dx, by + bh + dy), (bx + bw, by + bh)], "#7e3020"))
    out.append(face([(bx, by), (bx + bw, by), (bx + bw, by + bh), (bx, by + bh)], "#a03f2a"))
    out.append(ink(f"M{bx + 30} {by + bh * 0.62} L{bx + bw - 60} {by + bh * 0.6}", 1.6, "rgb(0 0 0 / .14)"))
    font = 'font-family="IBM Plex Mono, ui-monospace, monospace" font-size="16" fill="currentColor"'

    def dim(ax, ay, bx_, by_, label, lx, ly, anchor="middle"):
        """A dimension line from a to b with end ticks and a label."""
        ux, uy = bx_ - ax, by_ - ay
        n = math.hypot(ux, uy)
        px, py = -uy / n * 8, ux / n * 8
        out.append(ink(f"M{ax + px:.1f} {ay + py:.1f} L{ax - px:.1f} {ay - py:.1f}", 1.8))
        out.append(ink(f"M{bx_ + px:.1f} {by_ + py:.1f} L{bx_ - px:.1f} {by_ - py:.1f}", 1.8))
        out.append(ink(f"M{ax:.1f} {ay:.1f} L{bx_:.1f} {by_:.1f}", 1.4))
        out.append(f'<text x="{lx}" y="{ly}" text-anchor="{anchor}" {font}>{label}</text>')

    dim(bx, by + bh + 22, bx + bw, by + bh + 22, "215", bx + bw / 2, by + bh + 46)
    dim(bx - 22, by, bx - 22, by + bh, "65", bx - 34, by + bh / 2 + 6, "end")
    dim(bx + bw + 20, by + bh + 8, bx + bw + dx + 20, by + bh + dy + 8, "102.5", bx + bw + dx + 30, by + bh + dy + 26, "start")
    # A folding rule lying in front of it.
    rx, ry = 120, GROUND - 6
    pts = [(rx, ry), (rx + 60, ry - 8), (rx + 120, ry - 2), (rx + 180, ry - 10)]
    for (ax, ay), (cx, cy) in zip(pts, pts[1:]):
        out.append(ink(f"M{ax} {ay} L{cx} {cy}", 7, "#e8b85c"))
        for k in range(1, 7):
            t = k / 7
            tx, ty = ax + (cx - ax) * t, ay + (cy - ay) * t
            out.append(ink(f"M{tx:.1f} {ty - 3:.1f} L{tx:.1f} {ty + (1 if k % 2 else -1):.1f}", 1, "#5c4a20"))
    # The rest, stacked on a pallet: courses laid crosswise, neat.
    px0, px1 = 500, 720
    out.append(ink(f"M{px0} {GROUND - 18} L{px1} {GROUND - 18}", 4))
    for k in range(4):
        x = px0 + 8 + k * (px1 - px0 - 16) / 3
        out.append(ink(f"M{x:.1f} {GROUND - 16} L{x:.1f} {GROUND - 2}", 6))
    out.append(ink(f"M{px0 - 2} {GROUND - 2} L{px1 + 2} {GROUND - 2}", 3))
    y = GROUND - 20
    for c in range(6):
        y -= BH + 3
        n = 4 if c % 2 == 0 else 8
        w = (px1 - px0 - 4 - (n - 1) * 3) / n
        for k in range(n):
            out.append(brick(px0 + 2 + k * (w + 3), y, w, BH, random.choice(BRICKS)))
    # A strap over the stack.
    out.append(ink(f"M{px0 + 60} {y - 2} L{px0 + 60} {GROUND - 20}", 2.4))
    out.append(ink(f"M{px1 - 60} {y - 2} L{px1 - 60} {GROUND - 20}", 2.4))
    return svg("One brick measured up, the rest stacked on a pallet, a folding rule on the ground", out)


for name, draw in (
    ("install", install),
    ("pipelines", pipelines),
    ("self-hosting", self_hosting),
    ("reference", reference),
):
    (HERE / f"{name}.svg").write_text(draw())
    print("wrote", HERE / f"{name}.svg")
