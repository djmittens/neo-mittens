"""Delos Icons: the bar's icons, drawn as outline geometry on an 18 px grid.

Coordinates are pixels, y down, (0,0) the top left of an 18x18 cell. A 1 px
line has its centre on .5 so both edges land on whole pixels (DESIGN.md §8),
and lines run upright or at 45 degrees wherever they can. Every shape is a
closed polygon; strokes are turned into outlines here, so a font (nonzero
fill) can carry them. Holes wind the other way.

build.py turns ICONS into ../fonts/DelosIcons.ttf; a glyph's codepoint is
U+100000 plus its index in ORDER, so add new icons at the end.
"""
import math

W = 1.0  # stroke, px


def _area(poly):
    return sum(x0 * y1 - x1 * y0 for (x0, y0), (x1, y1) in zip(poly, poly[1:] + poly[:1])) / 2


def oriented(poly, positive=True):
    return poly if (_area(poly) > 0) == positive else poly[::-1]


def seg(x0, y0, x1, y1, w=W, cap="square"):
    """A straight stroke as a rectangle; square caps reach w/2 past each end."""
    dx, dy = x1 - x0, y1 - y0
    n = math.hypot(dx, dy)
    ux, uy = dx / n, dy / n
    px, py = -uy * w / 2, ux * w / 2
    e = w / 2 if cap == "square" else 0
    a = (x0 - ux * e, y0 - uy * e)
    b = (x1 + ux * e, y1 + uy * e)
    return [oriented([(a[0] + px, a[1] + py), (b[0] + px, b[1] + py),
                      (b[0] - px, b[1] - py), (a[0] - px, a[1] - py)])]


def poly(*pts, w=W, closed=False):
    out = []
    pairs = list(zip(pts, pts[1:] + ((pts[0],) if closed else ())))
    for (x0, y0), (x1, y1) in pairs:
        out += seg(x0, y0, x1, y1, w)
    return out


def _pt(cx, cy, r, deg):
    a = math.radians(deg)
    return (cx + r * math.cos(a), cy - r * math.sin(a))  # degrees counter-clockwise, y down


def arc(cx, cy, r, d0, d1, w=W, steps=None):
    """A band between r-w/2 and r+w/2 from d0 to d1 degrees (counter-clockwise)."""
    steps = steps or max(8, int(abs(d1 - d0) / 6))
    outer = [_pt(cx, cy, r + w / 2, d0 + (d1 - d0) * i / steps) for i in range(steps + 1)]
    inner = [_pt(cx, cy, r - w / 2, d1 - (d1 - d0) * i / steps) for i in range(steps + 1)]
    return [oriented(outer + inner)]


def ring(cx, cy, r, w=W):
    n = 64
    o = [_pt(cx, cy, r + w / 2, 360 * i / n) for i in range(n)]
    i_ = [_pt(cx, cy, r - w / 2, 360 * i / n) for i in range(n)]
    return [oriented(o, True), oriented(i_, False)]


def dot(cx, cy, r):
    return [oriented([_pt(cx, cy, r, 360 * i / 32) for i in range(32)])]


def box(x0, y0, x1, y1, w=W):
    """A 1 px outline whose outer edge is the rectangle x0..x1, y0..y1 (whole pixels)."""
    o = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
    i_ = [(x0 + w, y0 + w), (x1 - w, y0 + w), (x1 - w, y1 - w), (x0 + w, y1 - w)]
    return [oriented(o, True), oriented(i_, False)]


def rect(x0, y0, x1, y1):
    """A filled rectangle on whole pixels."""
    return [oriented([(x0, y0), (x1, y0), (x1, y1), (x0, y1)])]


# The workspace cells' window marks: a 7 px box standing on the baseline (so a
# count set beside it in small print lines up), its kind as one mark inside.
# They are 8 px wide, not 18, so four fit across a cell.
def win_box():
    return box(0, 8, 7, 15)


def rune(dx=0):
    """The Bluetooth rune, every line upright or at 45 degrees."""
    x = 8.5 + dx
    return (seg(x, 2.5, x, 15.5)
            + poly((x, 2.5), (x + 3.5, 6), (x - 3, 12.5))
            + poly((x, 15.5), (x + 3.5, 12), (x - 3, 5.5)))


def speaker():
    return box(2, 6, 6, 12) + poly((5.5, 6.5), (9.5, 2.5), (9.5, 15.5), (5.5, 11.5))


def mic():
    return (arc(9, 5, 2.5, 0, 180) + arc(9, 9, 2.5, 180, 360)
            + seg(6.5, 5, 6.5, 9, cap="butt") + seg(11.5, 5, 11.5, 9, cap="butt")
            + arc(9, 9, 5, 180, 360) + seg(9, 14, 9, 15.5) + seg(6.5, 15.5, 11.5, 15.5))


def lan_boxes():
    return box(7, 1, 11, 5) + box(1, 12, 5, 16) + box(7, 12, 11, 16) + box(13, 12, 17, 16)


ICONS = {
    "headphones": (arc(9, 10, 6.5, 0, 180) + seg(2.5, 10, 2.5, 11, cap="butt") + seg(15.5, 10, 15.5, 11, cap="butt")
                   + box(1, 10, 5, 16) + box(13, 10, 17, 16)),
    "speaker": speaker() + arc(9.5, 9, 3.5, -45, 45) + arc(9.5, 9, 6.5, -50, 50),
    "speaker-muted": speaker() + seg(12.5, 6.5, 16.5, 10.5) + seg(16.5, 6.5, 12.5, 10.5),
    "mic": mic(),
    "mic-muted": mic() + seg(2.5, 2.5, 15.5, 15.5),
    "lan": lan_boxes() + seg(8.5, 5, 8.5, 12, cap="butt") + seg(2.5, 8.5, 14.5, 8.5)
           + seg(2.5, 8.5, 2.5, 12, cap="butt") + seg(14.5, 8.5, 14.5, 12, cap="butt"),
    "lan-down": lan_boxes() + seg(8.5, 5, 8.5, 6.5, cap="butt") + seg(2.5, 10.5, 2.5, 12, cap="butt")
                + seg(14.5, 10.5, 14.5, 12, cap="butt") + seg(8.5, 10.5, 8.5, 12, cap="butt")
                + seg(7.5, 7.5, 9.5, 9.5, w=1) + seg(9.5, 7.5, 7.5, 9.5, w=1),
    "wifi": arc(9, 14.5, 3, 45, 135) + arc(9, 14.5, 6.5, 45, 135) + arc(9, 14.5, 10, 50, 130) + dot(9, 14.5, 1.1),
    "bluetooth": rune(),
    "bluetooth-connected": rune() + dot(3, 9, 1) + dot(15, 9, 1),
    "bluetooth-off": rune() + seg(2.5, 2.5, 15.5, 15.5),
    "sleep": (poly((1.5, 10.5), (7.5, 10.5), (1.5, 16.5), (7.5, 16.5))
              + poly((8.5, 5.5), (12.5, 5.5), (8.5, 9.5), (12.5, 9.5))
              + poly((13.5, 1.5), (16.5, 1.5), (13.5, 4.5), (16.5, 4.5))),
    "awake": (arc(9, 14.4, 8.3, 32.5, 147.5) + arc(9, 3.6, 8.3, 212.5, 327.5) + ring(9, 9, 2.5)),
    # Picking a colour is targeting a pixel: the reticle of §7's Target, which
    # stays on whole pixels where a 45-degree pipette cannot.
    "eyedropper": (ring(8.5, 8.5, 5) + seg(8.5, 0.5, 8.5, 2.5) + seg(8.5, 14.5, 8.5, 16.5)
                   + seg(0.5, 8.5, 2.5, 8.5) + seg(14.5, 8.5, 16.5, 8.5) + dot(8.5, 8.5, 1)),
    "kill": box(1, 2, 17, 16) + seg(1, 5.5, 17, 5.5, cap="butt") + seg(6.5, 8.5, 11.5, 13.5) + seg(11.5, 8.5, 6.5, 13.5),
}

ICONS.update({
    "w-win": win_box(),
    # a prompt's chevron as whole pixels: at this size a 45-degree line blurs
    "w-term": win_box() + rect(1, 9, 2, 10) + rect(2, 10, 3, 11) + rect(3, 11, 4, 12)
              + rect(2, 12, 3, 13) + rect(1, 13, 2, 14),
    "w-web": win_box() + seg(1, 9.5, 6, 9.5, cap="butt"),
    "w-chat": win_box() + rect(1, 15, 2, 16),
    "w-game": win_box() + seg(2.5, 11.5, 4.5, 11.5) + seg(3.5, 10.5, 3.5, 12.5),
    "w-media": win_box() + rect(2, 9, 3, 14) + rect(3, 10, 4, 13) + rect(4, 11, 5, 12),
})

ORDER = ["headphones", "speaker", "speaker-muted", "mic", "mic-muted", "lan", "lan-down", "wifi",
         "bluetooth", "bluetooth-connected", "bluetooth-off", "sleep", "awake", "eyedropper", "kill",
         "w-win", "w-term", "w-web", "w-chat", "w-game", "w-media"]

# Advance widths in px where a glyph is not a full 18 px cell.
ADVANCE = {name: 8 for name in ORDER if name.startswith("w-")}
