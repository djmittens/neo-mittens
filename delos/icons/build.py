#!/usr/bin/env python3
"""Build delos/fonts/DelosIcons.ttf ("Delos Icons") from drawn.py.

    python3 delos/icons/build.py [OUT.ttf]

One em is the 18 px cell at 64 units a pixel, the baseline 3 px above its
bottom, so at font-size 18px every unit of drawn.py lands where it was drawn.
Glyph i of drawn.ORDER is U+100000 + i. Needs fontTools.
"""
import os
import sys

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from drawn import ADVANCE, ICONS, ORDER  # noqa: E402

PX = 64
UPM = 18 * PX
BASE = 15  # baseline, px from the top of the cell
FIRST = 0x100000


def glyph(polys):
    pen = TTGlyphPen(None)
    for poly in polys:
        x, y = poly[0]
        pen.moveTo((round(x * PX), round((BASE - y) * PX)))
        for x, y in poly[1:]:
            pen.lineTo((round(x * PX), round((BASE - y) * PX)))
        pen.closePath()
    return pen.glyph()


def build(out):
    names = [".notdef"] + ORDER
    fb = FontBuilder(UPM, isTTF=True)
    fb.setupGlyphOrder(names)
    fb.setupCharacterMap({FIRST + i: name for i, name in enumerate(ORDER)})
    fb.setupGlyf({".notdef": TTGlyphPen(None).glyph(), **{n: glyph(ICONS[n]) for n in ORDER}})
    # The left side bearing must be each glyph's own xMin: the rasteriser moves
    # the outline so that its left edge lands on it, and a bearing of 0 slides
    # every icon left by its empty margin.
    glyf = fb.font["glyf"]
    lsb = {}
    for n in names:
        glyf[n].recalcBounds(glyf)
        lsb[n] = getattr(glyf[n], "xMin", 0)
    fb.setupHorizontalMetrics({n: (ADVANCE.get(n, 18) * PX, lsb[n]) for n in names})
    fb.setupHorizontalHeader(ascent=BASE * PX, descent=-(18 - BASE) * PX)
    fb.setupNameTable({"familyName": "Delos Icons", "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=BASE * PX, sTypoDescender=-(18 - BASE) * PX, sTypoLineGap=0,
                usWinAscent=BASE * PX, usWinDescent=(18 - BASE) * PX)
    fb.setupPost()
    fb.save(out)


if __name__ == "__main__":
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "..", "fonts", "DelosIcons.ttf")
    build(out)
    print("wrote", os.path.normpath(out))
