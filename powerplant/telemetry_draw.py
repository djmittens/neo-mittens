"""Draws the launcher's two telemetry panels, in the manner of the show's screens.

    host panel    this machine: who it is, its four vitals, a dial of its
                  cores, its memory, disk and video memory as columns of
                  cells, and three monitors (CPU, GPU, the network link)
    fleet panel   what waits on you: everything that needs a person, in one
                  list, the most pressing first; under it, small, who is at
                  work (the Claude sessions here and the fleet's workspaces),
                  what they are doing, and the state of the machinery

The forms are taken from the show's own stills (catalogued in the delos
repository's research/ANALYSIS.md; the parts are named in its DESIGN.md), not invented:
  - identity as a lockup: a small two-line label, a hairline, the name large,
    its state in brackets (season 4's `CELL ENCLOSURES [SECURE]`);
  - vitals as `HR: 110`: a label with a colon, a large light numeral, and a
    line of small print under the label (the hosts' tablets);
  - the dial of Maeve's tablet: a spoke per core, bars of cells, a dot ring,
    a hub whose knob points at one spoke, readouts set on a curve;
  - columns of cells with their names turned on their side, and a ruler;
  - a monitor as a trace under a slanted tab, with a grid, a scale and a
    threshold line, beside a card of its mean and limits (the build vitals);
  - many like things as tiles on a bus: filled when at work, outlined when
    idle, hatched when broken; clusters as honeycombs.

Every mark is read from the machine or the fleet. Where the show has small
print for tone, these panels carry real secondary values: a mean, a peak, a
limit, an age, an ID.

Nothing here needs GTK. Each panel is drawn by one function onto a cairo
context, from a plain dictionary, so it can be rendered off screen as well.

A panel arrives the way the show's screens do: in a chain, each instrument in
its turn and as its line work before it is itself (schedule(), below). For
that a panel can be drawn twice, once onto a Lines context, and while it is
drawn Ink notes where each of its parts is.
"""
import math
import urllib.parse

import cairo
import gi

gi.require_version("Pango", "1.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Pango, PangoCairo  # noqa: E402

import delos  # noqa: E402
import telemetry  # noqa: E402

TAU = math.pi * 2

# name: (font, size in px, letter-spacing in px)
STYLES = {
    "micro": ("Share Tech Mono", 10, 0.3),  # small print: keys, scales, ages
    "mono": ("Share Tech Mono", 12, 0),  # what someone is doing
    "label": ("Saira Semi-Expanded Semi-Bold", 9.5, 1.3),
    "tab": ("Saira Semi-Expanded Bold", 9.5, 1.1),
    "name": ("Saira Semi-Expanded Medium", 12.5, 0.6),
    "vital": ("Saira Semi-Expanded Bold", 12.5, 0.4),
    "ident": ("Saira Semi-Expanded Medium", 19, 0),
    "stat": ("Saira Semi-Expanded Light", 17, 0),
    "title": ("Saira Semi-Expanded Light", 27, 0.8),
    "numeral": ("Saira Semi-Expanded Extra-Light", 37, 0),
    "figure": ("Saira Semi-Expanded Extra-Light", 78, 0),
}
_fonts = {}

# How a thing's state is drawn: (colour, share of it in the fill).
STATES = {
    "busy": ("busy", 0.26),  # at work
    "shell": ("aqua", 0.16),  # waiting on something it started
    "waiting": ("warn", 0.12),  # waiting on you
    "fail": ("fail", 0.0),  # broken: hatched
    "idle": ("aqua", 0.0),  # nothing: an outline
}


def level_colour(level):
    """The colour of a level that fills up: amber near the top, red at it."""
    if level >= telemetry.FAIL_AT:
        return "fail"
    return "warn" if level >= telemetry.WARN_AT else "aqua_hi"


def amount(gigabytes):
    """A size in the largest fitting unit: 870M, 8.7G, 1.2T."""
    if gigabytes >= 1000:
        return f"{gigabytes / 1024:.1f}T"
    if gigabytes >= 10:
        return f"{gigabytes:.0f}G"
    if gigabytes >= 1:
        return f"{gigabytes:.1f}G"
    return f"{gigabytes * 1024:.0f}M"


class Lines(cairo.Context):
    """A context on which a panel comes out as its line work alone.

    Whatever is filled is outlined instead, unless it is itself a line (a
    hairline, a tick). Strokes are left as they are. Ink sets no type on one.
    """

    def fill(self):
        left, top, right, bottom = self.fill_extents()
        if right - left <= 2.5 or bottom - top <= 2.5:
            cairo.Context.fill(self)
        else:
            self.set_line_width(1)
            cairo.Context.stroke(self)


def schedule(marks, tempo=1.0):
    """When each part of a panel arrives, worked out from where its parts were drawn (Ink.marks).

    The show builds a screen in a chain, never all at once and never as a
    curtain: the name first, then each instrument in its turn, each as its
    line work before it is itself, and whatever is a line (a trace, a bus,
    a row of text) drawn on from where it starts. Here: the identity; the
    vitals one after another; the dial swept round from the top like a hand
    going round a clock; the columns; each monitor's frame and then its trace
    drawn across; the bus drawn out and the tiles hung on it in turn; each
    active unit's chip and then its lines written out; the cluster drawn
    across and its services after it. Values are never animated: what
    arrives is the finished drawing, let through in this order.

    Returns (steps, when the last is done). Times are milliseconds from the
    panel's start, stretched by `tempo`. A step is a dict: "box" (x, y, wide,
    high); "way", how its box opens ("right", "down", "round" for the dial,
    None for all at once); "lines" and "full", when its line work and the
    part itself are due, each None, a time, or (start, end) for a part that
    is drawn on; "start" and "end", when the first of that begins and the
    last of it is over; and for the dial "centre".
    """
    steps = []
    clock = bus_at = 0.0

    def step(mark, way=None, lines=None, full=None):
        def at(stage):
            if stage is None:
                return None
            return tuple(time * tempo for time in stage) if isinstance(stage, tuple) else stage * tempo

        times = [time for stage in (at(lines), at(full)) if stage is not None
                 for time in (stage if isinstance(stage, tuple) else (stage,))]
        steps.append({"box": (mark["x"], mark["y"], mark["w"], mark["h"]), "way": way, "lines": at(lines),
                      "full": at(full), "centre": (mark.get("cx"), mark.get("cy")),
                      "start": min(times), "end": max(times)})

    for mark in marks:
        kind = mark["kind"]
        if kind == "identity":
            step(mark, lines=0, full=24)
            clock = 44
        elif kind == "vital":
            step(mark, full=clock)
            clock += 16
        elif kind in ("rule", "heading", "chip"):
            step(mark, full=clock)
        elif kind == "dial":
            step(mark, "round", lines=(clock, clock + 130), full=(clock + 26, clock + 156))
            clock += 60
        elif kind == "scale":
            step(mark, lines=clock, full=clock + 24)
        elif kind == "column":
            step(mark, lines=clock, full=clock + 30)
            clock += 18
        elif kind == "list":
            step(mark, full=clock + 30)
        elif kind == "chart":
            step(mark, "right", lines=(clock, clock + 90), full=(clock + 22, clock + 112))
        elif kind == "card":
            step(mark, lines=clock + 30, full=clock + 112)
            clock += 45
        elif kind == "busline":
            bus_at = clock
            step(mark, "right", full=(clock, clock + 50))
            clock += 34
        elif kind == "trunk":
            step(mark, "down", full=(bus_at + 30, bus_at + 120))
            clock = max(clock - 60, bus_at)  # what follows the tiles starts while the last of them land
        elif kind == "tile":
            step(mark, lines=clock, full=clock + 24)
            clock += 7
        elif kind == "line":
            step(mark, "right", full=(clock + 6, clock + 56))
            clock += 10
        elif kind == "comb":
            step(mark, "right", lines=(clock, clock + 80), full=(clock + 26, clock + 106))
            clock += 50
        elif kind == "service":
            step(mark, lines=clock, full=clock + 24)
            clock += 18
    return steps, max((one["end"] for one in steps), default=0.0)


def showing(steps, since):
    """What of a panel is on screen `since` ms into its arrival, as a list to paint in order.

    Each entry is (which picture, shape): "lines" or "full", and either
    ("box", x, y, wide, high) or ("pie", centre x, centre y, from, to) with
    the two ends of the sector as fractions of a turn clockwise from the top.
    """
    def reached(stage):
        if stage is None:
            return 0.0
        if isinstance(stage, tuple):
            start, end = stage
            part = min(1.0, max(0.0, (since - start) / (end - start)))
            return 1 - (1 - part) ** 2  # quick at first, then settling
        return 1.0 if since >= stage else 0.0

    def shape(step, begin, end):
        x, y, wide, high = step["box"]
        if step["way"] == "right":
            return "box", x + wide * begin, y, wide * (end - begin), high
        if step["way"] == "down":
            return "box", x, y + high * begin, wide, high * (end - begin)
        if step["way"] == "round":
            return ("pie", *step["centre"], begin, end, x, y, wide, high)
        return "box", x, y, wide, high

    # Everything above the highest part that is still arriving is simply there:
    # one piece of the picture, however many parts it holds. Only what is in
    # motion, and what stands beside it, is put together part by part.
    settled = min((step["box"][1] for step in steps if since < step["end"]), default=None)
    if settled is None:
        return [("full", ("box", 0, 0, 1e6, 1e6))]
    seen = [("full", ("box", 0, 0, 1e6, settled))] if settled > 0 else []
    for step in steps:
        if since < step["start"]:
            continue
        x, y, wide, high = step["box"]
        if since >= step["end"]:
            if y + high > settled:  # the part of it under that line
                seen.append(("full", ("box", x, max(y, settled), wide, y + high - max(y, settled))))
            continue
        full = reached(step["full"])
        lines = max(full, reached(step["lines"]))
        if full > 0:
            seen.append(("full", shape(step, 0.0, full)))
        if lines > full:  # the line work runs ahead of the part itself and gives way to it
            seen.append(("lines", shape(step, full, lines)))
    return seen


def arrive(cr, picture, lines, steps, since):
    """Paints a panel part-way through arriving onto a cairo context (the GTK side composes textures instead)."""
    for which, (form, *numbers) in showing(steps, since):
        source = picture if which == "full" else lines
        if source is None:
            continue
        cr.save()
        if form == "box":
            cr.rectangle(*numbers)
        else:
            cx, cy, begin, end, x, y, wide, high = numbers
            cr.rectangle(x, y, wide, high)
            cr.clip()
            cr.move_to(cx, cy)
            cr.arc(cx, cy, wide + high, -math.pi / 2 + begin * TAU, -math.pi / 2 + end * TAU)
            cr.close_path()
        cr.clip()
        cr.set_source_surface(source, 0, 0)
        cr.paint()
        cr.restore()


class Ink:
    """A cairo context with the Delos palette, its type and its shapes."""

    def __init__(self, cr, palette, knob=True):
        self.cr = cr
        self.lines_only = isinstance(cr, Lines)
        self.marks = []  # where each part of the panel was drawn, in the order drawn (mark())
        self.draw_knob = knob  # without it the dial's knob is left out, to be drawn as a moving part
        self.knob = None  # (centre x, centre y, the angle it points at)
        self.c = {key[3:]: value for key, value in palette.items()}
        glass, aqua = self.c["glass"], self.c["aqua"]
        # steps of slate between the glass and the line colour, for flat fills
        self.c["slate1"] = delos.mix(glass, aqua, 0.07)
        self.c["slate2"] = delos.mix(glass, aqua, 0.17)
        self.c["slate3"] = delos.mix(glass, aqua, 0.32)

    def set(self, colour, alpha=1.0):
        self.cr.set_source_rgba(*delos.rgb(self.c.get(colour, colour)), alpha)

    def mark(self, kind, x, y, wide, high, **more):
        """Notes that a part of this kind occupies this box. schedule() turns the notes into an arrival."""
        self.marks.append({"kind": kind, "x": x, "y": y, "w": wide, "h": high, **more})

    def mixed(self, colour, share):
        """The glass with `share` of `colour` in it, as a colour."""
        return delos.mix(self.c["glass"], self.c.get(colour, colour), share)

    # ---- the pixel grid --------------------------------------------------
    #
    # A panel is drawn in units of its own and shown at the size the monitor
    # calls for (telemetry.py), so a unit is not always a whole number of the
    # picture's pixels. The edges of boxes and frames are moved onto the
    # pixels, and a hairline is kept a whole number of them thick: lines stay
    # sharp at any size. Curves and slants are left to be smoothed.

    def pixels(self):
        """How many of the picture's pixels a unit of the drawing is, or None where the drawing is turned."""
        matrix = self.cr.get_matrix()
        if matrix.xy or matrix.yx or matrix.xx <= 0:
            return None
        return matrix.xx * self.cr.get_target().get_device_scale()[0]

    def on_pixels(self, x, y, middle=False):
        """This point moved to the nearest corner of a pixel, or to the middle of the pixel it is in. In units."""
        cr = self.cr
        scale = cr.get_target().get_device_scale()[0]  # the picture's pixels to what cairo calls the device
        at = [value * scale for value in cr.user_to_device(x, y)]
        at = [math.floor(value) + 0.5 if middle else math.floor(value + 0.5) for value in at]
        return cr.device_to_user(*(value / scale for value in at))

    def hair(self, wide=1.0):
        """A line `wide` units thick, as a whole number of pixels, in units."""
        pixels = self.pixels()
        return max(1, math.floor(wide * pixels + 0.5)) / pixels if pixels else wide

    def snapped(self, x, y, wide, high, inset=0.0):
        """This box with its edges on the picture's pixels, never thinner than one.

        inset: in pixels, taken off every side (half a hairline gives the middle of a frame's edge).
        """
        pixels = self.pixels()
        if not pixels:
            return x, y, wide, high
        if wide < 0:
            x, wide = x + wide, -wide
        if high < 0:
            y, high = y + high, -high
        left, top = self.on_pixels(x, y)
        right, bottom = self.on_pixels(x + wide, y + high)
        right = max(right, left + 1 / pixels) if wide else left
        bottom = max(bottom, top + 1 / pixels) if high else top
        inset /= pixels
        return left + inset, top + inset, right - left - 2 * inset, bottom - top - 2 * inset

    # ---- type ----------------------------------------------------------

    def layout(self, string, style, width=None):
        font, size, spacing = STYLES[style]
        if style not in _fonts:
            _fonts[style] = Pango.FontDescription.from_string(font)
            _fonts[style].set_absolute_size(size * Pango.SCALE)
        layout = PangoCairo.create_layout(self.cr)
        layout.set_font_description(_fonts[style])
        attributes = Pango.AttrList()
        attributes.insert(Pango.attr_font_features_new("tnum"))
        if spacing:
            attributes.insert(Pango.attr_letter_spacing_new(int(spacing * Pango.SCALE)))
        layout.set_attributes(attributes)
        layout.set_text(string, -1)
        if width is not None:
            layout.set_width(int(max(width, 1) * Pango.SCALE))
            layout.set_ellipsize(Pango.EllipsizeMode.END)
        return layout

    def measure(self, string, style):
        return self.layout(string, style).get_pixel_size()[0] - STYLES[style][2]

    def text(self, x, baseline, string, style, colour="text", alpha=1.0, align=0.0, width=None):
        """Sets `string` on `baseline`. `align` is where x falls in it: 0 its left, 1 its right.

        Returns the width it took, without the letter-spacing after its last letter.
        """
        if not string:
            return 0
        layout = self.layout(string, style, width)
        wide = layout.get_pixel_size()[0] - STYLES[style][2]
        if self.lines_only:
            return wide
        self.set(colour, alpha)
        self.cr.move_to(round(x - wide * align), round(baseline - layout.get_baseline() / Pango.SCALE))
        PangoCairo.show_layout(self.cr, layout)
        return wide

    def run(self, x, baseline, parts, align=0.0):
        """Sets several (string, style, colour) pieces one after another. Returns the width."""
        wide = sum(self.measure(string, style) + gap for string, style, _colour, gap in parts)
        at = x - wide * align
        for string, style, colour, gap in parts:
            at += self.text(at, baseline, string, style, colour) + gap
        return wide

    def turned(self, x, y, string, style, colour="text", alpha=1.0):
        """Sets `string` reading upwards, its baseline on the vertical at x, starting at y."""
        self.cr.save()
        self.cr.translate(x, y)
        self.cr.rotate(-math.pi / 2)
        self.text(0, 0, string, style, colour, alpha)
        self.cr.restore()

    def curved(self, cx, cy, radius, middle, string, style, colour="text", under=True):
        """Sets `string` on a circle, centred on the angle `middle` (radians, clockwise from east).

        `under` is for the lower half: the letters stand with their heads to
        the centre and read left to right. Otherwise they stand on the circle,
        heads outwards.
        """
        letters = [(letter, self.measure(letter, style) + STYLES[style][2] + 0.6) for letter in string]
        total = sum(wide for _, wide in letters)
        turn = -1 if under else 1  # which way reading goes round
        at = middle - turn * total / 2 / radius
        for letter, wide in letters:
            angle = at + turn * wide / 2 / radius
            self.cr.save()
            self.cr.translate(cx + radius * math.cos(angle), cy + radius * math.sin(angle))
            self.cr.rotate(angle + (-math.pi / 2 if under else math.pi / 2))
            self.text(0, 0, letter, style, colour, align=0.5)
            self.cr.restore()
            at += turn * wide / radius

    # ---- shapes ----------------------------------------------------------

    def box(self, x, y, wide, high, colour, alpha=1.0):
        """A filled rectangle. A hairline is one of these, a pixel thick."""
        self.set(colour, alpha)
        self.cr.rectangle(*self.snapped(x, y, wide, high))
        self.cr.fill()

    def outline(self, x, y, wide, high, colour, alpha=1.0):
        """The edge of a box, a hairline thick, inside it."""
        self.set(colour, alpha)
        thick = self.hair()
        self.cr.set_line_width(thick)
        self.cr.rectangle(*self.snapped(x, y, wide, high, inset=0.5 * thick * (self.pixels() or 1)))
        self.cr.stroke()

    def stroke(self, points, colour, alpha=1.0, wide=1.0, closed=False):
        """A line through these points. One a unit thick is a hairline: it is put on the pixels."""
        if wide == 1.0 and self.pixels():
            points = [self.on_pixels(*point, middle=True) for point in points]
            wide = self.hair()
        self.cr.move_to(*points[0])
        for point in points[1:]:
            self.cr.line_to(*point)
        if closed:
            self.cr.close_path()
        self.set(colour, alpha)
        self.cr.set_line_width(wide)
        self.cr.stroke()

    def ring(self, cx, cy, radius, colour, alpha=1.0, wide=1.0, dash=None):
        self.cr.new_sub_path()
        self.cr.arc(cx, cy, radius, 0, TAU)
        self.set(colour, alpha)
        self.cr.set_line_width(wide)
        if dash:
            self.cr.set_dash(dash)
        self.cr.stroke()
        self.cr.set_dash([])

    def notched(self, x, y, wide, high, notch=7, corner="bottom-left", line=False):
        """The path of a card: a rectangle with one corner cut, its edges on the pixels.

        line: the path of its edge instead, to be stroked a hairline thick (hair()).
        """
        cr = self.cr
        x, y, wide, high = self.snapped(x, y, wide, high, inset=0.5 * self.hair() * (self.pixels() or 1) if line else 0)
        if corner == "bottom-left":
            points = [(x, y), (x + wide, y), (x + wide, y + high), (x + notch, y + high), (x, y + high - notch)]
        else:  # top-right
            points = [(x, y), (x + wide - notch, y), (x + wide, y + notch), (x + wide, y + high), (x, y + high)]
        cr.move_to(*points[0])
        for point in points[1:]:
            cr.line_to(*point)
        cr.close_path()

    def tab(self, x, y, string, fill="slate3", colour="text", high=14):
        """A name in a tab with a slanted end, its top-left corner at (x, y). Returns its width."""
        wide = self.measure(string, "tab") + 14
        cr = self.cr
        left, top, _wide, tall = self.snapped(x, y, wide, high)
        cr.move_to(left, top)
        cr.line_to(x + wide, top)
        cr.line_to(x + wide + high * 0.55, top + tall)
        cr.line_to(left, top + tall)
        cr.close_path()
        self.set(fill)
        cr.fill()
        self.text(x + 6, y + high - 4, string, "tab", colour)
        return wide + high * 0.55

    def hatch(self, x, y, wide, high, colour, alpha=0.5, pitch=5):
        """Diagonal lines over a rectangle: the mark of a thing that is out."""
        cr = self.cr
        cr.save()
        cr.rectangle(x, y, wide, high)
        cr.clip()
        self.set(colour, alpha)
        cr.set_line_width(1)
        offset = -high
        while offset < wide:
            cr.move_to(x + offset, y + high)
            cr.line_to(x + offset + high, y)
            offset += pitch
        cr.stroke()
        cr.restore()

    def hexagon(self, cx, cy, radius):
        """The path of a hexagon with flat top and bottom."""
        for corner in range(6):
            angle = corner * TAU / 6
            point = (cx + radius * math.cos(angle), cy + radius * math.sin(angle))
            (self.cr.line_to if corner else self.cr.move_to)(*point)
        self.cr.close_path()

    def node(self, x, y, size=6, colour="aqua_hi"):
        """A junction on a bus: a small bright square with a halo."""
        self.box(x - size / 2 - 3, y - size / 2 - 3, size + 6, size + 6, colour, 0.16)
        self.box(x - size / 2, y - size / 2, size, size, colour)


# ---- pieces both panels share ------------------------------------------------

IDENTITY_HIGH = 54
VITALS_HIGH = 36


def identity(ink, x, y, wide, path, note, label, name, state, state_colour, rows):
    """Who this is: a line of small print, then label | NAME [STATE], and a few keys at the right."""
    ink.text(x, y + 9, path, "micro", "text_faint")
    ink.text(x + wide, y + 9, note, "micro", "text_dim", align=1)
    ink.box(x, y + 14, wide, 1, "aqua", 0.22)
    for line, word in enumerate(label):
        ink.text(x + 36, y + 31 + line * 12, word, "label", "text_dim", align=1)
    ink.box(x + 43, y + 22, 1, 24, "aqua", 0.6)
    ink.run(x + 52, y + 45, [
        (name, "title", "aqua_hi", 12), ("[", "title", "aqua", 1),
        (state, "title", state_colour, 1), ("]", "title", "aqua", 0)])
    for line, (key, value) in enumerate(rows[:3]):
        ink.run(x + wide, y + 27 + line * 11, [
            (f"{key}:", "micro", "text_faint", 6), (value, "micro", "text_dim", 0)], align=1)
    ink.mark("identity", x, y, wide, IDENTITY_HIGH + 4)
    return y + IDENTITY_HIGH


def vitals(ink, x, y, wide, readings, numerals="numeral"):
    """The vitals, as the tablets set a host's: `HR: 110`, with small print under the label.

    `readings` is (label, numeral, small print, colour) each. `numerals` is
    the style the numbers are set in: a size down where the panel has a
    larger figure of its own.
    """
    lead = [max(ink.measure(f"{label}:", "vital"), ink.measure(small, "micro")) + 8
            for label, _numeral, small, _colour in readings]
    widths = [lead[place] + ink.measure(numeral, numerals) for place, (_, numeral, _, _) in enumerate(readings)]
    gap = (wide - sum(widths)) / max(1, len(readings) - 1)
    left = x
    for place, (label, numeral, small, colour) in enumerate(readings):
        ink.text(round(left), y + 13, f"{label}:", "vital", "text")
        ink.text(round(left), y + 27, small, "micro", "text_dim")
        ink.text(round(left + lead[place]), y + 28, numeral, numerals, colour)
        ink.mark("vital", round(left) - 1, y, widths[place] + 2, VITALS_HIGH + 4)
        left += widths[place] + gap
    ink.box(x, y + VITALS_HIGH + 6, wide, 1, "aqua", 0.14)
    ink.mark("rule", x, y + VITALS_HIGH + 5, wide, 3)
    return y + VITALS_HIGH + 7


# ---- the host panel -------------------------------------------------------------

DIAL = 268
SEGMENTS = 8  # cells on a core's spoke
COLUMN_CELLS = 20
MONITOR_LOW, MONITOR_HIGH = 58, 104  # a monitor's height, at least and at most
RULER_HIGH = 15
CARD_WIDE = 96
LINK_FLOOR = 256 * 1024  # the link's scale never tops out lower, so idle chatter stays small


def host_height(_state):
    """The least height the host panel needs."""
    return IDENTITY_HIGH + 12 + VITALS_HIGH + 7 + 12 + DIAL + 14 + 3 * MONITOR_LOW + 2 * 10 + RULER_HIGH


def draw_host(ink, wide, high, s):
    """Draws the host panel. Returns where its parts end, top to bottom, the last at `high`."""
    gpu = s.get("gpu") or {}
    worst = max(s.get("cpu", 0), s.get("mem", 0), s.get("disk", 0), gpu.get("vram", 0),
                (s.get("cpu_heat") or 0) / 100, (gpu.get("heat") or 0) / 95)
    state, state_colour = (("CRITICAL", "fail") if worst >= telemetry.FAIL_AT else
                           ("STRAINED", "warn") if worst >= telemetry.WARN_AT else ("NOMINAL", "ok"))
    loads = s.get("loads") or (0, 0, 0)
    y = identity(
        ink, 0, 0, wide, f"LINUX/{s.get('kernel', '').upper()}", f"//UP {telemetry.span(s.get('uptime', 0)).upper()}",
        ("HOST", "ID"), s.get("name", "HOST"), state, state_colour,
        [("LOAD", " ".join(f"{load:.1f}" for load in loads)),
         ("TASKS", str(s.get("tasks", 0))),
         ("SWAP", amount(s.get("swap_used", 0)))])

    def percent(level):
        return f"{round(level * 100):02d}"

    heat = f"{s['cpu_heat']:.0f}°C" if s.get("cpu_heat") else f"{s.get('core_count', 0)} CORES"
    readings = [
        ("CPU", percent(s.get("cpu", 0)), heat, level_colour(s.get("cpu", 0))),
        ("MEM", percent(s.get("mem", 0)), f"{s.get('mem_used', 0):.1f}/{s.get('mem_total', 0):.1f}G",
         level_colour(s.get("mem", 0))),
    ]
    if gpu:
        readings += [
            ("GPU", percent(gpu["use"]), f"{gpu['heat']:.0f}°C {gpu['power']:.0f}W", level_colour(gpu["use"])),
            ("VRAM", percent(gpu["vram"]), f"{gpu['vram_used']:.1f}/{gpu['vram_total']:.1f}G",
             level_colour(gpu["vram"])),
        ]
    else:
        readings += [("GPU", "--", "NO CARD", "text_faint"), ("VRAM", "--", "", "text_faint")]
    bands = [y + 6]
    y = vitals(ink, 0, y + 12, wide, readings)
    bands.append(y + 6)

    y += 12
    core_dial(ink, 0, y, DIAL, s)
    columns(ink, DIAL + 22, y, wide - DIAL - 22, DIAL, s)
    y += DIAL + 14
    bands.append(y - 7)
    return bands + monitors(ink, 0, y, wide, high - y, s) + [high]


def core_dial(ink, x, y, size, s):
    """A spoke per core: cells lit by its load, a dot where it is busy, its number at the rim.

    A green line across a spoke is the most that core did in the last
    minute. The hub's knob points at the busiest core, and the hub says
    which that is and what it carries.
    """
    cr = ink.cr
    cores = s.get("cores") or [0.0]
    peaks = s.get("core_peaks") or cores
    count = len(cores)
    cx, cy, rim = x + size / 2, y + size / 2, size / 2
    inner, outer = 66, rim - 22  # the bars' band
    step = (outer - inner) / SEGMENTS
    cell_wide = min(10, TAU * inner / count * 0.62)
    busiest = max(range(count), key=lambda core: cores[core])

    def angle(core):
        return -math.pi / 2 + core * TAU / count

    ink.tab(x, y, f"CORES/{count:02d}")
    ink.mark("dial", x, y, size, size, cx=cx, cy=cy, rim=rim)
    ink.box(x, y + size - 9, 1.4, 9, "ok")
    ink.text(x + 7, y + size - 1, "PEAK 60S", "micro", "text_faint")
    ink.ring(cx, cy, rim - 16, "aqua", 0.3)
    ink.ring(cx, cy, 50, "aqua", 0.55)
    for core, load in enumerate(cores):
        lit = min(SEGMENTS, round(load * SEGMENTS)) if load >= 0.03 else 0
        tint = level_colour(load)
        cr.save()
        cr.translate(cx, cy)
        cr.rotate(angle(core))
        for cell in range(SEGMENTS):
            cr.rectangle(inner + cell * step, -cell_wide / 2, step - 1.6, cell_wide)
            if cell < lit:
                ink.set("aqua" if tint == "aqua_hi" else tint)
                cr.fill()
            else:
                ink.set("aqua", 0.13)
                cr.fill()
        held = min(SEGMENTS, round(peaks[core] * SEGMENTS))
        if held > lit:
            cr.rectangle(inner + held * step - 2.6, -cell_wide / 2, 1.4, cell_wide)
            ink.set("ok", 0.9)
            cr.fill()
        # the dot on the inner ring
        cr.new_sub_path()
        cr.arc(58, 0, 2.1, 0, TAU)
        if load >= 0.5:
            ink.set("aqua_hi")
            cr.fill()
        else:
            ink.set("aqua", 0.5)
            cr.set_line_width(1)
            cr.stroke()
        cr.restore()
        number_at = rim - 7
        ink.text(cx + number_at * math.cos(angle(core)), cy + number_at * math.sin(angle(core)) + 3.5,
                 f"{core:02d}", "micro", "aqua_hi" if core == busiest else "text_faint", align=0.5)

    # the hub: a knob on an arm that points at the busiest core
    pointing = angle(busiest)
    ink.knob = (cx, cy, pointing)
    if ink.draw_knob:
        cr.save()
        cr.translate(cx, cy)
        cr.rotate(pointing)
        knob(ink)
        cr.restore()
    ink.ring(cx, cy, 13, "aqua_hi", 0.9, 1.6)
    # what the knob points at, set on a curve on the side of the hub away from it
    under = math.sin(pointing) < 0  # the knob is in the upper half: write underneath
    middle = math.pi / 2 if under else -math.pi / 2
    for side, string in ((-1, f"CORE:[{busiest:02d}]"), (1, f"LOAD:[{round(cores[busiest] * 100):02d}]%")):
        # reading goes anticlockwise underneath and clockwise on top: either way the first is on the left
        ink.curved(cx, cy, 45 if under else 37, middle + side * 0.74 * (-1 if under else 1), string,
                   "micro", "text", under=under)


KNOB_REACH = 56  # how far from the hub's centre the knob's arm ends


def knob(ink):
    """The dial's knob, pointing east from the origin: a pill on an arm."""
    cr = ink.cr
    ink.box(33, -0.5, 21, 1, "aqua_hi")
    cr.new_sub_path()
    cr.arc(14, 0, 6.5, math.pi / 2, math.pi * 3 / 2)
    cr.arc(27, 0, 6.5, -math.pi / 2, math.pi / 2)
    cr.close_path()
    ink.set("glass")
    cr.fill_preserve()
    ink.set("aqua_hi")
    cr.set_line_width(1.6)
    cr.stroke()


def columns(ink, x, y, wide, high, s):
    """Memory, disk and video memory as columns of cells, a twentieth each, with a ruler.

    Each column's name stands on its side beside it, as on the tablets. What
    is free is written under it. The video memory's cells are split between
    whoever holds them, and a bracket ties each share to its line in the list
    underneath.
    """
    gpu = s.get("gpu") or {}
    cell_wide, cell_high, pitch = 24, 7, 9.5
    top = y + 6
    bottom = top + COLUMN_CELLS * pitch - (pitch - cell_high)
    column_pitch = 50
    first = x + 40

    def cell_top(cell):  # cell 0 is the lowest
        return bottom - cell_high - cell * pitch

    ink.mark("scale", x, y, 26, bottom + 30 - y)
    # the ruler, and the line above which a level is amber
    for mark in (0, 5, 10, 15, 20):
        edge = bottom - mark * pitch + (pitch - cell_high) / 2 if mark else bottom
        ink.box(x + 20, round(edge), 5, 1, "aqua", 0.5)
        ink.text(x + 17, round(edge) + 3.5, str(mark * 5), "micro", "text_faint", align=1)
    warn_edge = round(bottom - telemetry.WARN_AT * COLUMN_CELLS * pitch + (pitch - cell_high) / 2)
    ink.cr.set_dash([3, 3])
    ink.stroke([(x + 20, warn_edge + 0.5), (first + 2 * column_pitch + cell_wide + 4, warn_edge + 0.5)],
               "warn", 0.55)
    ink.cr.set_dash([])

    shares = []  # the video memory's holders: (first cell, cells, name, gigabytes)
    if gpu:
        at = 0.0
        for name, size in gpu.get("tenants", [])[:3]:
            start, at = at, at + size / gpu["vram_total"] * COLUMN_CELLS
            if round(at) > round(start):
                shares.append((round(start), round(at) - round(start), name, size))

    gauges = [
        ("MEM", s.get("mem"), amount(s.get("mem_total", 0) - s.get("mem_used", 0))),
        ("DISK", s.get("disk"), amount(s.get("disk_free", 0))),
        ("VRAM", gpu.get("vram"), amount(gpu.get("vram_total", 0) - gpu.get("vram_used", 0)) if gpu else ""),
    ]
    for place, (name, level, free) in enumerate(gauges):
        left = first + place * column_pitch
        ink.mark("column", left - 14, y, column_pitch, bottom + 30 - y)
        ink.turned(left - 5, bottom, name, "label", "text_dim" if level is not None else "text_faint")
        lit = round((level or 0) * COLUMN_CELLS)
        tint = level_colour(level or 0)
        for cell in range(COLUMN_CELLS):
            if cell < lit:
                share = 1.0
                if name == "VRAM" and shares:
                    owner = next((n for n, (start, cells, _, _) in enumerate(shares)
                                  if start <= cell < start + cells), None)
                    share = (1.0, 0.62, 0.4)[owner] if owner is not None else 0.28
                ink.box(left, cell_top(cell), cell_wide, cell_high, "aqua" if tint == "aqua_hi" else tint, share)
            else:
                ink.outline(left, cell_top(cell), cell_wide, cell_high, "aqua", 0.2)
        if level is not None:
            ink.text(left + cell_wide / 2, bottom + 14, free, "micro", "text", align=0.5)
            ink.text(left + cell_wide / 2, bottom + 25, "FREE", "micro", "text_faint", align=0.5)

    # who holds the video memory
    bracket = first + 2 * column_pitch + cell_wide + 5
    row = bottom + 43
    ink.mark("list", bracket + 7, y, x + wide - bracket - 7, bottom - y)
    ink.mark("list", x, bottom + 33, wide, 12 * max(1, len(shares)) + 4)
    for number, (start, cells, name, size) in enumerate(shares, 1):
        high_y, low_y = cell_top(start + cells - 1), cell_top(start) + cell_high
        if cells > 1:
            ink.stroke([(bracket, high_y + 0.5), (bracket + 4.5, high_y + 0.5), (bracket + 4.5, low_y - 0.5),
                        (bracket, low_y - 0.5)], "aqua", 0.7)
            ink.text(bracket + 9, (high_y + low_y) / 2 + 3.5, f"{number:02d}", "micro", "aqua")
        ink.text(x, row, f"{number:02d}", "micro", "aqua")
        ink.text(x + 18, row, name.upper(), "micro", "text_dim", width=wide - 70)
        ink.text(x + wide, row, amount(size), "micro", "text", align=1)
        row += 12
    if gpu and not shares:
        ink.text(x, row, "//VIDEO MEMORY UNCLAIMED", "micro", "text_faint")


def monitors(ink, x, y, wide, high, s):
    """Three monitors over the last ten minutes: CPU, GPU and the network link, on one time ruler.

    Returns where the first two end.
    """
    gap = 10
    each = min(MONITOR_HIGH, max(MONITOR_LOW, (high - RULER_HIGH - 2 * gap) / 3))
    each = math.floor(each)
    trends = s.get("trends") or {}
    gpu = s.get("gpu") or {}
    chart_wide = wide - CARD_WIDE - 8

    def parts(top):
        ink.mark("chart", x, top, chart_wide + 1, each + 1)
        ink.mark("card", x + chart_wide + 7, top, CARD_WIDE + 1, each + 1)

    monitor(ink, x, y, wide, each, "CPU LOAD", "CPU", trends.get("cpu", []), ("MEM", trends.get("mem", [])))
    parts(y)
    y += each + gap
    ends = [y - gap / 2]
    if gpu:
        monitor(ink, x, y, wide, each, "GPU LOAD", "GPU", trends.get("gpu", []), ("VRAM", trends.get("vram", [])))
    else:
        monitor(ink, x, y, wide, each, "GPU LOAD", "GPU", [], ("VRAM", []))
    parts(y)
    y += each + gap
    ends.append(y - gap / 2)
    link(ink, x, y, wide, each, s)
    parts(y)
    y += each
    ink.mark("scale", x, y + 1, wide, RULER_HIGH + 3)
    # the ruler the three share: a tick a minute
    minutes = telemetry.HISTORY * telemetry.TREND_SECONDS // 60
    for minute in range(minutes + 1):
        tick = round(x + chart_wide - minute * chart_wide / minutes)
        ink.box(min(tick, x + chart_wide - 1), y + 2, 1, 5 if minute % 5 == 0 else 3, "aqua", 0.5)
    ink.text(x + chart_wide, y + 15, "NOW", "micro", "text_dim", align=1)
    ink.text(x + chart_wide / 2, y + 15, f"-{minutes // 2}M", "micro", "text_faint", align=0.5)
    ink.text(x, y + 15, f"-{minutes}M", "micro", "text_faint")
    return ends


def chart_frame(ink, x, y, wide, high, name, legend=None):
    """A monitor's chart: its name in a tab, the grid, the plot's box. Returns that box."""
    tab_high = 14
    top = y + tab_high
    plot = (x, top, wide, high - tab_high)
    ink.box(*plot, "slate1")
    ink.box(x, top, wide, 1, "slate3")
    tab_wide = ink.tab(x, y, name)
    if legend:
        ink.cr.set_dash([4, 2])
        ink.stroke([(x + tab_wide + 10, y + 7.5), (x + tab_wide + 26, y + 7.5)], "text_dim")
        ink.cr.set_dash([])
        ink.text(x + tab_wide + 29, y + 11, legend, "micro", "text_faint")
    minutes = telemetry.HISTORY * telemetry.TREND_SECONDS // 60
    for minute in range(1, minutes):
        ink.box(round(x + wide - minute * wide / minutes), top + 1, 1, plot[3] - 1, "aqua", 0.07)
    return plot


def trace_points(values, plot, top_value=1.0):
    x, y, wide, high = plot
    pitch = wide / (telemetry.HISTORY - 1)
    return [(x + wide - (len(values) - 1 - n) * pitch,
             y + 1 + (1 - min(max(value / top_value, 0.0), 1.0)) * (high - 2))
            for n, value in enumerate(values)]


def monitor(ink, x, y, wide, high, name, code, values, second):
    """A trace of a level, with what else moves with it dashed behind, and a card of its mean and limits."""
    cr = ink.cr
    second_name, second_values = second
    plot = chart_frame(ink, x, y, wide - CARD_WIDE - 8, high, name, second_name)
    px, py, pw, ph = plot
    half = round(py + 1 + (ph - 2) / 2)
    ink.box(px, half, pw, 1, "aqua", 0.1)
    ink.text(px + 4, half + 11, "50", "micro", "text_faint")
    # the line above which a level is amber, as on the columns
    warn_edge = round(py + 1 + (1 - telemetry.WARN_AT) * (ph - 2))
    cr.set_dash([1, 3])
    ink.stroke([(px, warn_edge + 0.5), (px + pw, warn_edge + 0.5)], "warn", 0.85)
    cr.set_dash([])

    if len(second_values) > 1:
        cr.set_dash([4, 2])
        ink.stroke(trace_points(second_values, plot), "text_dim", 0.9)
        cr.set_dash([])
    if len(values) > 1:
        points = trace_points(values, plot)
        cr.move_to(points[0][0], py + ph)
        for point in points:
            cr.line_to(*point)
        cr.line_to(points[-1][0], py + ph)
        cr.close_path()
        ink.set("aqua", 0.13)
        cr.fill()
        ink.stroke(points, "aqua_hi", 1.0, 1.3)
        ink.box(points[-1][0] - 3, points[-1][1] - 2, 4, 4, "aqua_hi")
    elif not values:
        ink.text(px + pw / 2, py + ph / 2 + 4, "//NO SIGNAL", "micro", "text_faint", align=0.5)

    left = x + wide - CARD_WIDE
    card(ink, left, y, CARD_WIDE, high, code)
    if values:
        mean, peak, low = sum(values) / len(values), max(values), min(values)
        ink.text(left + 10, y + 34, "MEAN", "micro", "text_faint")
        ink.run(left + CARD_WIDE - 9, y + 35, [
            ("[", "stat", "aqua", 1), (f"{round(mean * 100):02d}", "stat", "text", 1), ("]", "stat", "aqua", 0)],
            align=1)
        ink.box(left + 10, y + 42, CARD_WIDE - 19, 1, "aqua", 0.3)
        ink.text(left + 10, y + 55, "PK", "micro", "text_faint")
        peak_tint = level_colour(peak)
        ink.text(left + 26, y + 55, f"{round(peak * 100):02d}", "mono", "text" if peak_tint == "aqua_hi" else peak_tint)
        ink.text(left + 52, y + 55, "LO", "micro", "text_faint")
        ink.text(left + 68, y + 55, f"{round(low * 100):02d}", "mono", "text_dim")


def card(ink, x, y, wide, high, code):
    """A readout card: a flat block with one corner cut, its code in a tab."""
    ink.notched(x, y, wide, high)
    ink.set("slate1")
    ink.cr.fill()
    ink.notched(x, y, wide, high, line=True)
    ink.set("aqua", 0.3)
    ink.cr.set_line_width(ink.hair())
    ink.cr.stroke()
    ink.tab(x, y, code, "slate3")


def link(ink, x, y, wide, high, s):
    """The network link: what came down as bars above the line, what went up below it."""
    trends = s.get("trends") or {}
    down, up = trends.get("down", []), trends.get("up", [])
    name = (s.get("net") or "offline").upper()
    plot = chart_frame(ink, x, y, wide - CARD_WIDE - 8, high, f"LINK {name}")
    px, py, pw, ph = plot
    top = max([LINK_FLOOR] + down + up)  # bytes a second at the top of the scale
    axis = round(py + ph * 0.62)
    ink.box(px, axis, pw, 1, "aqua", 0.35)
    ink.text(px + 4, py + 12, f"{telemetry.rate(top).replace(' ', '')}/S", "micro", "text_faint")
    pitch = pw / (telemetry.HISTORY - 1)
    for values, colour, alpha, reach in (
            (down, "aqua_hi", 0.95, -(axis - py - 3)), (up, "text_dim", 0.9, py + ph - axis - 3)):
        for n, value in enumerate(values):
            length = reach * min(value / top, 1.0)
            if abs(length) >= 0.5:
                left = px + pw - (len(values) - 1 - n) * pitch - 1.5
                ink.box(max(left, px), min(axis, axis + length) + (1 if length > 0 else 0), 2.2,
                        abs(length), colour, alpha)
    left = x + wide - CARD_WIDE
    card(ink, left, y, CARD_WIDE, high, "LINK")
    for line, (mark, value, colour) in enumerate((
            ("DN", s.get("net_down", 0), "text"), ("UP", s.get("net_up", 0), "text_dim"))):
        base = y + 34 + line * 20
        ink.text(left + 10, base, mark, "micro", "text_faint")
        ink.text(left + CARD_WIDE - 9, base, telemetry.rate(value).replace(" ", ""), "mono", colour, align=1)
    ink.box(left + 10, y + 41, CARD_WIDE - 19, 1, "aqua", 0.3)


# ---- the fleet panel ------------------------------------------------------------
#
# One question owns this panel: does anything need you? Everything that waits
# on a person is gathered into one list, the most pressing first, and that
# list is the panel's figure. Who is at work, what they are doing and the
# state of the machinery are support: small, underneath, and only loud where
# they turn into something that needs you (then they are in the list too).
#
# What each means of the design language is spent on:
#   size       the one huge numeral is how many things wait; names are the
#              things themselves; everything else is small print
#   place      what waits is at the top and gets all the room that is left
#   solid fill only on what waits on a person and is serious; all else is
#              outline, so the solid shapes are read first
#   colour     red: something is stopped or broken; amber: something waits on
#              a person; aqua: routine, and structure; blue: at work; faint: idle
#   brackets   a count or a state; two slashes, a status note
#   chips      a numbered chip and a leader for each thing in the list
#   a ruler    how long each thing has waited, all on one scale

NEED_HIGH = 34  # a row of the list
NEED_ROWS = 4  # the fewest rows the list is given
CELL_WIDE, CELL_HIGH, CELL_GAP = 34, 22, 4  # a unit in the roster
ROSTER_LABEL = 58
DOING_HIGH = 13
DOING_ROWS = 3  # the lines kept for the units at work however long the list above them is
MACHINERY_HIGH = 62
# kind of need: (its name, its colour, whether its chip is solid), in the order of how pressing it is
KINDS = {
    "you": ("ON YOU", "warn", True),  # a session on this machine waits for your answer
    "down": ("DOWN", "fail", True),  # a part of the machinery does not answer
    "andon": ("ANDON", "fail", True),  # the fleet's line is stopped on a ticket
    "stall": ("STALL", "warn", True),  # a ticket cannot go on without a person
    "triage": ("TRIAGE", "aqua_hi", False),  # a proposal waits to be sorted
    "problem": ("PROBLEM", "text_dim", False),  # something failed and is being tried again
}


def unit_of(session):
    """A session's tag and ID for its tile: `neo-mittens-08` is NEO-MITTENS, 08."""
    name = session["name"]
    head, dash, tail = name.rpartition("-")
    if dash and 0 < len(tail) <= 3:
        return head.upper(), tail.upper()
    return name.upper(), name[:2].upper()


def units_of(s):
    """Who is at work: (the sessions on this machine, the fleet's open workspaces), each as a small dict.

    A unit's "waits" is what waits on a person about it and stops or holds it
    (a session that waits for your answer, a ticket with its andon pulled or
    stalled), as (its kind's name, its colour, how long it has waited), or
    None. Such a unit is drawn filled in that colour, as its row in the list
    of what waits is.
    """
    held = {}  # what waits, by what it is about (a session's name, "repo#number"): the most pressing of each
    for item in waiting(s):
        label, colour, solid = kind_of(item)
        if solid and item["ref"]:
            held.setdefault(item["ref"], (label, colour, item["age"]))
    sessions = []
    for session in s.get("sessions", []):
        tag, ident = unit_of(session)
        sessions.append({
            "waits": held.get(session["name"]),
            "tag": tag, "id": ident, "status": session["status"],
            "state": {"waiting": "ON YOU"}.get(session["status"], session["status"].upper()),
            "for": session["for"], "name": session["name"].upper(),
            "about": "  ›  ".join(filter(None, [session.get("title"), session.get("doing")])),
            "open": ("session", session["pid"]) if session.get("pid") else None,
        })
    web = (s.get("fleet") or {}).get("web")  # the warden's own page, where each workspace has an address
    workspaces = []
    for unit in s.get("workspaces", []):
        status = {"working": "busy", "error": "fail", "blocked": "waiting", "waiting_slot": "shell"}.get(
            unit["state"], "idle")
        state = (f"STEP{unit['step']}" if unit.get("step") and status == "busy" else
                 {"no_turn": "IDLE", "waiting_slot": "QUEUED", "blocked": "HELD", "working": "BUSY"}.get(
                     unit["state"], unit["state"].upper()))
        doing = " ".join(filter(None, [unit.get("tool"), unit.get("arg")]))
        mason, ident = (unit.get("mason") or "?").upper(), unit.get("ident") or "--"
        # a thing that waits names a ticket or a pull request: this workspace's, if either number is its own
        about = [f"{unit.get('repo')}#{number}" for number in (unit.get("ticket"), unit.get("pull")) if number]
        workspaces.append({
            "waits": next((held[ref] for ref in about if ref in held), None),
            "tag": mason, "id": ident, "status": status, "state": state, "for": unit["for"],
            "name": f"{mason} {'#' if unit.get('ticket') else ''}{ident}",
            "about": "  ›  ".join(filter(None, [unit.get("repo"), doing])),
            # the warden's page is under ui/: its bare address redirects to one that does not exist
            "open": (("url", f"{web}/ui/#/ws/{urllib.parse.quote(unit['key'], safe='')}")
                     if web and unit.get("key") else None),
        })
    return sessions, workspaces


def at_work(units):
    """The units that are not idle: the busy first, then the broken, those waiting on you, those in a shell."""
    order = ("busy", "fail", "waiting", "shell")
    return sorted((unit for unit in units if unit["status"] in order), key=lambda unit: order.index(unit["status"]))


def rested(units):
    """The idle units, the one that was at work last first."""
    return sorted((unit for unit in units if unit["status"] == "idle"), key=lambda unit: unit["for"])


def waiting(s):
    """Everything that waits on a person, the most pressing first, the longest-waiting first within a kind.

    Each is a dict: "kind" (a key of KINDS), "ref" (what it is called),
    "title" (what is wrong, in words), "age" (seconds it has waited, or
    None) and "open" (what a click on it leads to: ("url", an address),
    ("session", the process of a session here), or None). From three places:
    the sessions on this machine that wait for your answer, the machinery
    that does not answer, and the fleet's own list of what needs a person.
    """
    fleet = s.get("fleet") or {}
    now = s.get("now") or 0
    found = []
    for session in s.get("sessions", []):
        if session["status"] == "waiting":
            found.append({"kind": "you", "ref": session["name"], "age": session["for"],
                          "open": ("session", session["pid"]) if session.get("pid") else None,
                          "title": session.get("title") or "a session here waits for your answer"})
    if fleet.get("reachable") is False:
        found.append({"kind": "down", "ref": fleet.get("host") or "fleet", "age": None, "open": None,
                      "title": f"the fleet does not answer: {fleet.get('error') or 'unreachable'}"})
    agent = fleet.get("agent")
    if agent and not agent["active"]:
        found.append({"kind": "down", "ref": f"{s.get('node') or 'node'}/agent", "age": None, "open": None,
                      "title": f"this machine's fleet agent is {agent['state']}"})
    for node in fleet.get("nodes") or []:
        for runtime, ready, reason in node["runtimes"]:
            if not ready:
                found.append({"kind": "down", "ref": f"{node['name']}/{runtime}", "age": None, "open": None,
                              "title": f"not ready: {reason}"})
    for provider, used, ceiling in fleet.get("quota") or []:
        if used >= ceiling * 100:
            found.append({"kind": "down", "ref": f"quota/{provider}", "age": None, "open": None,
                          "title": f"{used:.0f}% used, at its ceiling of {ceiling * 100:.0f}%"})
    for item in (fleet.get("needs") or {}).get("items") or []:
        found.append({"kind": item["kind"], "ref": item.get("ref") or item["kind"], "title": item.get("title") or "",
                      "age": max(0, now - item["since"]) if item.get("since") and now else None,
                      "open": ("url", item["href"]) if item.get("href") else None})
    order = list(KINDS)
    return sorted(found, key=lambda item: (order.index(item["kind"]) if item["kind"] in order else len(order),
                                           -(item["age"] or 0)))


def kind_of(item):
    # a kind the fleet has that is not known here is shown under its own name
    return KINDS.get(item["kind"], (item["kind"].replace("_", " ").upper(), "text_dim", False))


def roster_rows(count, wide=452):
    across = (wide - ROSTER_LABEL + CELL_GAP) // (CELL_WIDE + CELL_GAP)
    return min(2, math.ceil(count / across)) if count else 0


def fleet_height(s):
    """The least height the fleet panel needs for what it has to show."""
    sessions, workspaces = units_of(s)
    high = FIGURE_HIGH + 8 + 28 + 10  # how many wait, by kind, and how long
    high += 18 + NEED_ROWS * NEED_HIGH + 12  # the list
    high += 18 + sum(roster_rows(len(units)) * (CELL_HIGH + CELL_GAP) + 2 for units in (sessions, workspaces))
    high += min(DOING_ROWS, len(at_work(sessions + workspaces))) * DOING_HIGH + 12
    return high + MACHINERY_HIGH


def draw_fleet(ink, wide, high, s, blink_on=True):
    """Draws the fleet panel: what waits on you, and under it who is at work and on what machinery."""
    fleet = s.get("fleet") or {}
    shift = fleet.get("shift") or {}
    sessions, workspaces = units_of(s)
    items = waiting(s)

    in_fleet = fleet.get("reachable") is not None
    host = (fleet.get("host") or "FLEET").upper()
    if not in_fleet:
        note = "//NO FLEET"
    elif not fleet["reachable"]:
        note = "//UNREACHABLE"
    elif not shift:
        note = "//ASKING"
    elif not shift.get("loaded"):
        note = "//NO SHIFT"
    else:
        note = "//SHIFT PAUSED" if shift.get("paused") else f"//SHIFT {shift.get('name', '').upper()}"
    # what is gravest among them names the state: something stopped or broken before something that only waits
    gravest = next((item for tint in ("fail", "warn") for item in items if kind_of(item)[1] == tint),
                   items[0] if items else None)
    if gravest:
        label, colour, _solid = kind_of(gravest)
        state = f"{sum(1 for item in items if item['kind'] == gravest['kind'])} {label}"
    elif in_fleet and fleet.get("reachable") and fleet.get("needs") is None:
        # the fleet has not yet said what waits (it takes its time): nothing is known to wait, which is not "clear"
        state, colour = "ASKING", "text_dim"
    else:
        state, colour = "CLEAR", "ok"
    rows = []
    if shift.get("loaded"):
        rows = [("MASONS", f"{shift.get('masons', 0):02d}"), ("QUEUE", f"{shift.get('queued', 0):02d}"),
                ("CLOSED", f"{shift.get('closed', 0):02d}")]

    def reading(name, kinds, small_when_none):
        mine = [item for item in items if item["kind"] in kinds]
        ages = [item["age"] for item in mine if item["age"] is not None]
        small = f"MAX {telemetry.span(max(ages)).upper()}" if ages else small_when_none if not mine else "NOW"
        tint = kind_of(mine[0])[1] if mine else "text_faint"
        return name, f"{len(mine):02d}" if mine else "--", small, tint

    old = (fleet.get("needs") or {}).get("age")
    stale = f"{telemetry.span(old).upper()} OLD" if old else "ASKING" if state == "ASKING" else None
    y = figure(ink, 0, 0, wide, f"WARDEN/{host}" if in_fleet else "CLAUDE/SESSIONS", note, f"{len(items):02d}",
               state, colour, rows, [
                   reading("HERE", ("you", "down"), "ALL WELL"),
                   reading("ANDON", ("andon",), stale or "LINE RUNS"),
                   reading("STALL", ("stall",), stale or "NONE HELD"),
                   reading("TRIAGE", ("triage",), stale or "SORTED")])

    y = age_ruler(ink, 0, y + 8, wide, items)

    # The list is as long as what waits, up to what leaves the support underneath its least. Who is at work
    # comes right under it and is written out in whatever room is left above the machinery, which keeps the
    # panel's foot: when little waits on you, the panel tells you more about who is at work.
    under = 18 + sum(roster_rows(len(units), wide) * (CELL_HIGH + CELL_GAP) + 2 for units in (sessions, workspaces))
    under += min(DOING_ROWS, len(at_work(sessions + workspaces))) * DOING_HIGH + 12 + MACHINERY_HIGH
    room = max(NEED_ROWS, int((high - under - (y + 10) - 18 - 12) // NEED_HIGH))
    y = needs_list(ink, 0, y + 10, wide, items, room, asking=state == "ASKING")

    y = roster(ink, 0, y + 12, wide, s, sessions, workspaces, blink_on)
    doing(ink, 0, y, wide, sessions, workspaces, high - MACHINERY_HIGH - 12 - y)
    machinery(ink, 0, high - MACHINERY_HIGH, wide, s)
    return [high]


def figure(ink, x, y, wide, path, note, count, state, colour, rows, readings):
    """The panel's figure: how many things wait on you, the largest thing on it.

    Beside the numeral, what is gravest among them in brackets, and under
    that the count by kind in small numerals, each with how long its oldest
    has waited. `rows` are a few keys at the right.
    """
    ink.text(x, y + 9, path, "micro", "text_faint")
    ink.text(x + wide, y + 9, note, "micro", "text_dim", align=1)
    ink.box(x, y + 14, wide, 1, "aqua", 0.22)
    ink.mark("identity", x, y, wide, 17)
    numeral_wide = ink.measure(count, "figure")
    ink.text(x - 3, y + 92, count, "figure", colour)
    ink.mark("vital", x, y + 18, numeral_wide + 2, FIGURE_HIGH - 18)
    left = x + numeral_wide + 14
    for line, word in enumerate(("WAITS", "ON YOU")):
        ink.text(left + 36, y + 31 + line * 12, word, "label", "text_dim", align=1)
    ink.box(left + 43, y + 22, 1, 24, "aqua", 0.6)
    ink.run(left + 52, y + 45, [("[", "title", "aqua", 1), (state, "title", colour, 1), ("]", "title", "aqua", 0)])
    for line, (key, value) in enumerate(rows[:3]):
        ink.run(x + wide, y + 27 + line * 11, [
            (f"{key}:", "micro", "text_faint", 6), (value, "micro", "text_dim", 0)], align=1)
    ink.mark("identity", left, y + 18, x + wide - left, 34)
    return vitals(ink, left, y + 58, x + wide - left, readings, numerals="stat")


FIGURE_HIGH = 58 + VITALS_HIGH + 7  # the figure block: its strip, the numeral, the count by kind


def age_ruler(ink, x, y, wide, items):
    """Every waiting thing as a tick on one scale of how long it has waited.

    Ten minutes at the left, a month at the right, each tenfold the same
    width: a fresh thing and a forgotten one are both plain to see.
    """
    low, top = 600.0, 30 * 86400.0
    ink.mark("scale", x, y, wide, 28)
    ink.text(x, y + 14, "WAITED", "label", "text_faint")
    left, span = x + 54, wide - 54 - 2

    def place(seconds):
        part = (math.log(min(max(seconds, low), top)) - math.log(low)) / (math.log(top) - math.log(low))
        return left + span * part

    ink.box(left, y + 15, span + 1, 1, "aqua", 0.4)
    for seconds, name, align in ((600, "10M", 0.0), (3600, "1H", 0.5), (86400, "1D", 0.5), (864000, "10D", 0.5),
                                 (top, "30D", 1.0)):
        ink.box(round(place(seconds)), y + 15, 1, 4, "aqua", 0.6)
        ink.text(place(seconds), y + 27, name, "micro", "text_faint", align=align)
    for item in reversed(items):  # the most pressing are drawn last, on top
        if item["age"] is not None:
            ink.box(round(place(item["age"])), y + 3, 2, 11, kind_of(item)[1], 0.9)
    return y + 28


def needs_list(ink, x, y, wide, items, room, asking=False):
    """What waits, one thing to a row: a numbered chip, what it is called, its kind and its wait, what is wrong."""
    shown = items[:room]
    tab_wide = ink.tab(x, y, "WAITING")
    ink.box(x, y + 14, wide, 1, "slate3")
    ink.mark("heading", x, y, wide, 16)
    ink.run(x + tab_wide + 8, y + 11, [
        ("[", "micro", "aqua", 3), (f"{len(items):02d}", "micro", "text", 3), ("]", "micro", "aqua", 0)])
    if len(items) > len(shown):
        ink.text(x + wide, y + 11, f"//{len(items) - len(shown)} MORE", "micro", "text_faint", align=1)
    y += 18
    if not shown:
        if asking:  # the fleet has not answered yet
            ink.text(x, y + 20, "//ASKING THE FLEET WHAT WAITS", "micro", "text_dim")
        else:
            ink.text(x, y + 20, "//NOTHING WAITS ON YOU", "micro", "ok")
        return y + NEED_HIGH
    for number, item in enumerate(shown, 1):
        label, colour, solid = kind_of(item)
        chip = 24
        ink.mark("chip", x, y + 2, chip + 6, NEED_HIGH - 5)
        ink.mark("line", x + chip + 6, y + 2, wide - chip - 6, 16)
        ink.mark("line", x + chip + 6, y + 19, wide - chip - 6, 14)
        if item["open"]:
            ink.mark("open", x, y, wide, NEED_HIGH, target=item["open"])
        if solid:
            ink.box(x, y + 4, chip, 14, colour)
        else:
            ink.outline(x, y + 4, chip, 14, colour, 0.8)
        ink.text(x + chip / 2, y + 15, f"{number:02d}", "tab", "void" if solid else colour, align=0.5)
        wait = f" {telemetry.span(item['age']).upper()}" if item["age"] is not None else ""
        tail = ink.text(x + wide, y + 15, f"//{label}{wait}", "micro", colour, align=1)
        ink.text(x + chip + 9, y + 15, item["ref"].upper(), "name", "text", width=wide - chip - 22 - tail)
        ink.box(x + chip / 2, y + 18, 1, 9, colour, 0.7)
        ink.box(x + chip / 2, y + 26, chip / 2 + 4, 1, colour, 0.7)
        ink.text(x + chip + 9, y + 30, item["title"], "mono", "text_dim", width=wide - chip - 9)
        y += NEED_HIGH
    return y


def roster(ink, x, y, wide, s, sessions, workspaces, blink_on):
    """Who is at work, small: a cell for each session here and each of the fleet's workspaces."""
    tab_wide = ink.tab(x, y, "AT WORK")
    ink.box(x, y + 14, wide, 1, "slate3")
    ink.mark("heading", x, y, wide, 16)
    tally = []
    for status, word in (("busy", "BUSY"), ("shell", "SHELL"), ("waiting", "WAIT"), ("fail", "FAILED"),
                         ("idle", "IDLE")):
        count = sum(1 for unit in sessions + workspaces if unit["status"] == status)
        if count:
            tally.append((f"//{count} {word}", "micro", "text_faint" if status == "idle" else STATES[status][0], 9))
    if tally:
        tally[-1] = tally[-1][:3] + (0,)
        ink.run(x + wide, y + 11, tally, align=1)
    else:
        ink.text(x + tab_wide + 8, y + 11, "//NOBODY", "micro", "text_faint")
    y += 18
    across = int((wide - ROSTER_LABEL + CELL_GAP) // (CELL_WIDE + CELL_GAP))
    blocks = [(s.get("node") or "LOCAL", sessions),
              ((s.get("fleet") or {}).get("host") or "FLEET", workspaces)]
    for name, units in blocks:
        if not units:
            continue
        ink.text(x, y + 15, name.upper()[:8], "micro", "text_faint")
        shown = units[:across * 2]
        for place, unit in enumerate(shown):
            unit_cell(ink, x + ROSTER_LABEL + (place % across) * (CELL_WIDE + CELL_GAP),
                      y + (place // across) * (CELL_HIGH + CELL_GAP), unit, blink_on)
        y += roster_rows(len(shown), wide) * (CELL_HIGH + CELL_GAP) + 2
    return y


def standing(unit):
    """A unit's state and how long it has been in it: what waits on a person about it, if anything does."""
    if unit.get("waits"):
        label, _colour, age = unit["waits"]
        return f"{label} {telemetry.span(age).upper()}" if age is not None else label
    return f"{unit['state']} {telemetry.span(unit['for']).upper()}"


def unit_cell(ink, x, y, unit, blink_on):
    """One session or workspace as a small cell: outlined when idle, edged when at work, hatched when broken."""
    colour, _fill = STATES[unit["status"]]
    idle = unit["status"] == "idle"
    ink.mark("tile", x, y, CELL_WIDE, CELL_HIGH)
    if unit.get("open"):
        ink.mark("open", x - 1, y - 1, CELL_WIDE + 2, CELL_HIGH + 2, target=unit["open"],
                 label=f"{unit['name']}  //{standing(unit)}")
    if unit.get("waits"):  # filled, as whatever waits on a person is
        ink.notched(x, y, CELL_WIDE, CELL_HIGH, 5, "top-right")
        ink.set(unit["waits"][1])
        ink.cr.fill()
        if unit["status"] == "busy" and blink_on:
            ink.box(x + CELL_WIDE - 10, y + 2, 4, 4, "void")  # above the ID, clear of its last figure
        ink.text(x + CELL_WIDE / 2, y + 15, unit["id"][:4], "tab", "void", align=0.5)
        return
    if unit["status"] == "fail":
        ink.hatch(x + 1, y + 1, CELL_WIDE - 2, CELL_HIGH - 2, "fail", 0.45)
    ink.notched(x, y, CELL_WIDE, CELL_HIGH, 5, "top-right", line=True)
    ink.set(colour, 0.22 if idle else 0.95)
    ink.cr.set_line_width(ink.hair())
    ink.cr.stroke()
    if not idle:
        ink.box(x, y, 2, CELL_HIGH, colour)
    if unit["status"] == "busy" and blink_on:
        ink.box(x + CELL_WIDE - 10, y + 2, 4, 4, colour)  # above the ID, clear of its last figure
    ink.text(x + CELL_WIDE / 2 + (0 if idle else 1), y + 15, unit["id"][:4], "tab", "text_faint" if idle else colour,
             align=0.5)


def doing(ink, x, y, wide, sessions, workspaces, room):
    """The units written out, in the room there is.

    A unit is a line (its ID, its name, the step in hand, its state and how
    long) or, where there is room, a row of two as the list of what waits has
    them. The room is given out in this order:

      1. a line each to whatever is at work, then to the idle sessions here
         (they are yours, and a click takes you to one);
      2. rows instead of lines to the sessions here, all of them or none,
         then likewise to the fleet's workspaces that are at work;
      3. lines to the fleet's idle workspaces.

    They are written in the roster's order: here first, then the fleet. What
    does not fit is counted in a last line.
    """
    wanted = at_work(sessions + workspaces) + rested(sessions)
    rest = rested(workspaces)
    fit = int(room // DOING_HIGH)
    if fit < 1 or not (wanted or rest):
        return y
    spare, lines = 0, []
    cut = len(wanted) > fit or (len(wanted) == fit and bool(rest))
    if cut:
        wanted = wanted[:fit - 1]  # the last line says how many more there are
    else:
        # a line is kept back for the idle workspaces, were it only to say how many they are
        spare = room - len(wanted) * DOING_HIGH - (DOING_HIGH if rest else 0)
    chosen = {id(unit) for unit in wanted}
    step = NEED_HIGH - DOING_HIGH  # what a row takes more than a line
    in_rows = set()
    for group in (sessions, at_work(workspaces)):
        group = [unit for unit in group if id(unit) in chosen]
        if group and spare >= len(group) * step:
            spare -= len(group) * step
            in_rows.update(id(unit) for unit in group)
    if not cut:
        left = int((spare + (DOING_HIGH if rest else 0)) // DOING_HIGH)
        lines = rest if len(rest) <= left else rest[:max(0, left - 1)]
    for unit in at_work(sessions) + rested(sessions) + at_work(workspaces):
        if id(unit) in chosen:
            y = (unit_row if id(unit) in in_rows else unit_line)(ink, x, y, wide, unit)
    for unit in lines:
        y = unit_line(ink, x, y, wide, unit)
    more = len(sessions) + len(workspaces) - len(chosen) - len(lines)
    if more:  # its line was kept for it above
        ink.mark("line", x, y, wide, DOING_HIGH)
        ink.text(x, y + 10, f"//{more} MORE", "micro", "text_faint")
        y += DOING_HIGH
    return y


UNIT_ID_WIDE = 34  # the column a unit's ID is written in


def unit_line(ink, x, y, wide, unit):
    """A unit on one line: its ID, its name, what it is about, and at the right its state and how long."""
    held = unit.get("waits")
    idle = unit["status"] == "idle" and not held
    colour = held[1] if held else "text_faint" if idle else STATES[unit["status"]][0]
    ink.mark("line", x, y, wide, DOING_HIGH)
    if unit.get("open"):
        ink.mark("open", x - 5, y, wide + 10, DOING_HIGH, target=unit["open"])
    tail = ink.text(x + wide, y + 10, standing(unit), "micro", colour, align=1)
    ink.text(x, y + 10, unit["id"][:4], "micro", colour)
    left = x + UNIT_ID_WIDE
    left += ink.text(left, y + 10, unit["name"], "micro", "text_dim" if idle else "text",
                     width=(wide - UNIT_ID_WIDE - tail) * 0.55) + 8
    ink.text(left, y + 10, f"›  {unit['about'] or '—'}", "micro", "text_faint" if idle else "text_dim",
             width=x + wide - tail - 10 - left)
    return y + DOING_HIGH


def unit_row(ink, x, y, wide, unit):
    """A unit in full, laid out as a thing that waits is: its ID in a chip, its name, its state and how long,
    and under them what it is about. The chip is outlined, and filled only where something waits on a
    person about the unit."""
    held = unit.get("waits")
    idle = unit["status"] == "idle" and not held
    colour = held[1] if held else STATES[unit["status"]][0]
    chip = UNIT_ID_WIDE
    ink.mark("chip", x, y + 2, chip + 6, NEED_HIGH - 5)
    ink.mark("line", x + chip + 6, y + 2, wide - chip - 6, 16)
    ink.mark("line", x + chip + 6, y + 19, wide - chip - 6, 14)
    if unit.get("open"):
        ink.mark("open", x, y, wide, NEED_HIGH, target=unit["open"])
    if held:
        ink.box(x, y + 4, chip, 14, colour)
    else:
        ink.outline(x, y + 4, chip, 14, colour, 0.28 if idle else 0.9)
        if not idle:
            ink.box(x, y + 4, 2, 14, colour)
    ink.text(x + chip / 2 + (0 if idle or held else 1), y + 15, unit["id"][:4], "tab",
             "void" if held else "text_faint" if idle else colour, align=0.5)
    tail = ink.text(x + wide, y + 15, f"//{standing(unit)}", "micro", "text_faint" if idle else colour, align=1)
    ink.text(x + chip + 9, y + 15, unit["name"], "name", "text_dim" if idle else "text",
             width=wide - chip - 22 - tail)
    ink.box(x + chip / 2, y + 18, 1, 9, colour, 0.28 if idle else 0.7)
    ink.box(x + chip / 2, y + 26, chip / 2 + 4, 1, colour, 0.28 if idle else 0.7)
    ink.text(x + chip + 9, y + 30, unit["about"] or "—", "mono", "text_faint" if idle else "text_dim",
             width=wide - chip - 9)
    return y + NEED_HIGH


RUNTIME_CODES = {"comfyui": "CMF", "llama": "LLM", "tunnel": "TUN"}


def machinery(ink, x, y, wide, s):
    """The machinery, in one band: the foreman and each node with its runtimes, then the four services."""
    fleet = s.get("fleet") or {}
    nodes = fleet.get("nodes") or []
    tab_wide = ink.tab(x, y, "CLUSTER")
    ink.box(x, y + 14, wide, 1, "slate3")
    ink.mark("heading", x, y, wide, 16)
    if fleet.get("reachable") is None:
        ink.text(x + tab_wide + 8, y + 11, "//THIS MACHINE IS IN NO FLEET", "micro", "text_faint")
    elif not fleet["reachable"]:
        ink.text(x + tab_wide + 8, y + 11, "//UNREACHABLE", "micro", "fail")
    else:
        down = sum(1 for node in nodes for _, ready, _ in node["runtimes"] if not ready)
        ink.text(x + tab_wide + 8, y + 11, f"//{down} RUNTIME{'' if down == 1 else 'S'} DOWN" if down
                 else "//EVERY RUNTIME READY", "micro", "fail" if down else "text_faint")
    top = y + 20
    comb_wide = 250
    ink.mark("comb", x, top, comb_wide, MACHINERY_HIGH - 20)
    if fleet.get("reachable"):
        columns_of = [("FOREMAN", [("OK" if fleet.get("ok") else "DEG", bool(fleet.get("ok")))])]
        this = (s.get("node") or "").lower()
        for node in sorted(nodes, key=lambda node: node["name"].lower() != this)[:2]:
            columns_of.append((node["name"].upper(), [(RUNTIME_CODES.get(runtime, runtime[:3].upper()), ready)
                                                      for runtime, ready, _ in node["runtimes"][:3]]))
        left = x
        for name, chips in columns_of:
            ink.text(left, top + 9, name[:9], "micro", "text_dim")
            at = left + 11
            for code, ready in chips:
                ink.hexagon(at, top + 27, 12.5)
                ink.set("fail" if not ready else ink.mixed("aqua", 0.2))
                ink.cr.fill()
                ink.hexagon(at, top + 27, 12)
                ink.set("fail" if not ready else "aqua", 1.0 if not ready else 0.6)
                ink.cr.set_line_width(ink.hair())
                ink.cr.stroke()
                ink.text(at, top + 30.5, code, "micro", "void" if not ready else "text", align=0.5)
                at += 24
            left += max(58, 24 * len(chips) + 12)
    # the four services, two by two
    cells = []
    ci = fleet.get("ci")
    if ci is not None:
        cells.append(("CI", f"{len(ci)} JOB{'' if len(ci) == 1 else 'S'}" if ci else "IDLE", "busy" if ci else None))
    llm = fleet.get("llm")
    if llm:
        cells.append(("LLM", f"{llm['speed']:.0f} TOK/S", "busy" if llm["last"] < 60 else None))
    if fleet.get("reachable"):
        leases, queued = fleet.get("leases", 0), fleet.get("waiting", 0)
        cells.append(("GPU", f"{leases} OUT {queued} WAIT" if leases or queued else "FREE",
                      "busy" if leases or queued else None))
    quota = fleet.get("quota") or []
    if quota:
        provider, used, ceiling = quota[0]
        level = used / 100
        cells.append((provider.upper()[:7], f"{used:.0f}% OF {ceiling * 100:.0f}",
                      "fail" if used >= ceiling * 100 else "warn" if level >= telemetry.WARN_AT * ceiling else None))
    gap = 6
    cell_left = x + comb_wide + 10
    cell_wide = (wide - comb_wide - 10 - gap) / 2
    for place, (caption, value, tint) in enumerate(cells[:4]):
        left = round(cell_left + (place % 2) * (cell_wide + gap))
        cell_top = top + (place // 2) * 21
        ink.mark("service", left, cell_top, round(cell_wide), 18)
        ink.box(left, cell_top, round(cell_wide), 18, ink.mixed(tint, 0.2) if tint else "slate1")
        ink.box(left, cell_top, 2, 18, tint or "slate3")
        ink.text(left + 7, cell_top + 12, caption, "micro", "text_faint")
        ink.text(left + round(cell_wide) - 6, cell_top + 12, value, "micro",
                 tint if tint in ("fail", "warn") else "text", align=1)
