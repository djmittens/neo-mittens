"""What the Delos-themed popups here share. Today that is volume-osd alone; the board is in Rust (delos-shell/).

Two things: the theme (the palette in ../delos/palette.css and the panel
frame drawn from it), and the plumbing of a popup that stays resident so that
it appears at once: one process per popup, reached over a datagram socket.

Importing this pulls in nothing slow, so the short-lived `show` commands can
use it too.
"""
import fcntl
import os
import re
import socket

HERE = os.path.dirname(os.path.realpath(__file__))
PALETTE_FILE = os.path.join(HERE, "..", "delos", "palette.css")
# Used when the palette file is missing or lacks a colour.
PALETTE_DEFAULTS = {
    "dl_void": "#030709", "dl_glass": "#0d1b20", "dl_line_dim": "#1f4a4c",
    "dl_aqua": "#52ddd3", "dl_aqua_hi": "#a8fff4", "dl_flash": "#effffc",
    "dl_text": "#d2ece8", "dl_text_dim": "#86aeaa", "dl_text_faint": "#4f7471",
    "dl_ok": "#93e46a", "dl_warn": "#f4b740", "dl_fail": "#ff3d3a", "dl_idle": "#5d7f7e",
    "dl_busy": "#7fa8ff",
}

RUNTIME_DIR = os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"


def load_palette():
    palette = dict(PALETTE_DEFAULTS)
    try:
        with open(PALETTE_FILE, encoding="utf-8") as file:
            palette.update(re.findall(r"@define-color\s+(\w+)\s+(#[0-9a-fA-F]{6})\b", file.read()))
    except OSError:
        pass
    return palette


def rgb(color):
    return tuple(int(color[i:i + 2], 16) / 255 for i in (1, 3, 5))


def css_rgba(color, alpha):
    red, green, blue = (round(channel * 255) for channel in rgb(color))
    return f"rgba({red}, {green}, {blue}, {alpha})"


def mix(color, other, share):
    """`color` with `share` of it replaced by `other`."""
    channels = (round((a * (1 - share) + b * share) * 255) for a, b in zip(rgb(color), rgb(other)))
    return "#{:02x}{:02x}{:02x}".format(*channels)


def _frame_layers(palette, opacity):
    """The background layers of a Delos panel, as (image, size, position) when it stands.

    1 px lines, bright ticks on three corners, the fourth cut. GTK has no
    clip-path, so the cut is a gradient that starts transparent, and every
    line is its own layer.
    """
    tick, aqua = palette["dl_aqua_hi"], palette["dl_aqua"]
    line, glass = css_rgba(aqua, 0.34), css_rgba(palette["dl_glass"], opacity)
    solid = f"linear-gradient({tick}, {tick})"
    plain = f"linear-gradient({line}, {line})"
    return {
        "tick_tl_h": (solid, "10px 1px", "0% 0%"),
        "tick_tl_v": (solid, "1px 10px", "0% 0%"),
        "tick_bl_h": (solid, "10px 1px", "0% 100%"),
        "tick_bl_v": (solid, "1px 10px", "0% 100%"),
        "tick_br_h": (solid, "10px 1px", "100% 100%"),
        "tick_br_v": (solid, "1px 10px", "100% 100%"),
        "cut": (f"linear-gradient(45deg, transparent 8.5px, {aqua} 8.5px, {aqua} 9.9px, transparent 9.9px)",
                "13px 13px", "100% 0%"),
        "top": (f"linear-gradient(to left, transparent 13px, {line} 13px)", "100% 1px", "50% 0%"),
        "right": (f"linear-gradient(to bottom, transparent 13px, {line} 13px)", "1px 100%", "100% 50%"),
        "left": (plain, "1px 100%", "0% 50%"),
        "bottom": (plain, "100% 1px", "50% 100%"),
        "fill": (f"linear-gradient(225deg, transparent 9.19px, {glass} 9.19px)", "100% 100%", "50% 50%"),
    }


def frame_css(palette, opacity=0.88):
    """The background properties that draw a Delos panel."""
    layers = _frame_layers(palette, opacity).values()
    return f"""
        background-image: {', '.join(image for image, _, _ in layers)};
        background-size: {', '.join(size for _, size, _ in layers)};
        background-position: {', '.join(position for _, _, position in layers)};
        background-repeat: no-repeat;"""


_unroll_class = None


def unroll_class():
    """The class of a box that brings what it holds on screen top first, and takes it off the same way.

    A Delos panel is not zoomed, faded or grown out of its middle: any of
    those reads as depth, and the show's screens are flat. Its top strip
    stands first, at its place and its size, and the rest unrolls from under
    it, a bright line riding the edge as it goes. Closing rolls it back up to
    the strip. Only a clip moves: what the box holds is laid out once, drawn
    once, and never scaled, so a frame of this costs next to nothing.

        Unroll(child, line_colour, bar)   `bar()` gives the strip's height when asked
        .open(delay, hold, unroll)        milliseconds: before the strip, the strip alone, the unrolling
        .close(roll)                      rolls up to the strip in `roll` ms and stays there
        .stand()                          all of it, at once

    GTK is loaded here, on first use, so that importing this module stays cheap.
    """
    global _unroll_class
    if _unroll_class:
        return _unroll_class
    import gi

    gi.require_version("Gdk", "4.0")
    gi.require_version("Graphene", "1.0")
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gdk, GLib, Graphene, Gtk

    class Unroll(Gtk.Box):
        def __init__(self, child, line_colour, bar=lambda: 0):
            super().__init__()
            self.append(child)
            self.bar = bar
            self.line = Gdk.RGBA()
            self.line.parse(line_colour)
            self.shown = None  # how many pixels from the top are let through; None is all of it
            self.motion = None  # a function of the milliseconds since it began, giving `shown`
            self.began = None
            self.ticking = 0
            self.warm = False  # the next picture also holds all of the child, all but unseen

        def do_snapshot(self, snapshot):
            child = self.get_first_child()
            if self.warm:
                # Once an opening, while only the strip stands: everything is drawn at a
                # 250th of its strength, so that its glyphs and icons are on the GPU by
                # the time the edge reaches them. Otherwise they are loaded as they are
                # unrolled and frames are dropped (measured: one in three).
                self.warm = False
                snapshot.push_opacity(0.004)
                self.snapshot_child(child, snapshot)
                snapshot.pop()
            if self.shown is None:
                self.snapshot_child(child, snapshot)
            elif self.shown > 0:
                wide = self.get_width()
                snapshot.push_clip(Graphene.Rect().init(0, 0, wide, self.shown))
                self.snapshot_child(child, snapshot)
                snapshot.pop()
                if self.shown < self.get_height():  # the edge it is unrolling at
                    snapshot.append_color(self.line, Graphene.Rect().init(0, self.shown - 1, wide, 1))

        def run(self, motion):
            self.motion, self.began = motion, None
            self.shown = motion(0)[0]
            self.queue_draw()
            if not self.ticking:
                self.ticking = self.add_tick_callback(self.tick)

        def tick(self, _widget, clock):
            now = clock.get_frame_time() / 1000
            if self.began is None:
                self.began = now
            before = self.shown
            self.shown, over = self.motion(now - self.began)
            if self.shown != before:
                self.queue_draw()
            if over:
                self.ticking = 0
                return GLib.SOURCE_REMOVE
            return GLib.SOURCE_CONTINUE

        def open(self, delay, hold, unroll):
            self.warm = True

            def motion(since):
                high = self.get_height()
                bar = min(self.bar(), high)
                if since < delay:
                    return 0, False
                if since < delay + hold or not high:
                    return bar, False
                part = (since - delay - hold) / unroll
                if part >= 1:
                    return None, True
                return round(bar + (high - bar) * (1 - (1 - part) ** 3)), False  # fast at first, then settling

            self.run(motion)

        def close(self, roll):
            def motion(since):
                high = self.get_height()
                bar = min(self.bar(), high)
                if since >= roll:
                    return bar, True
                return round(bar + (high - bar) * (1 - since / roll)), False

            self.run(motion)

        def stand(self):
            if self.ticking:
                self.remove_tick_callback(self.ticking)
                self.ticking = 0
            self.shown = None
            self.queue_draw()

    _unroll_class = Unroll
    return Unroll


def _socket_path(name):
    return os.path.join(RUNTIME_DIR, f"{name}.sock")


def send(name, message=b"show"):
    """Sends `message` to the resident process called `name`. False if there is none."""
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
        try:
            sock.sendto(message, socket.MSG_DONTWAIT, _socket_path(name))
        except OSError:
            return False
    return True


def claim(name):
    """Makes this process the resident one called `name`.

    Returns its socket, bound and non-blocking, or None when another process
    already is it. A lock decides that, not the socket: several commands
    racing to start the process (a held key) would otherwise each replace the
    socket of the one before and leave it running but unreachable.

    Call this before the slow GTK imports, so that messages sent meanwhile
    are queued.
    """
    lock = os.open(os.path.join(RUNTIME_DIR, f"{name}.lock"), os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(lock)
        return None
    claim.locks.append(lock)  # held for the life of the process
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    try:
        os.unlink(_socket_path(name))
    except FileNotFoundError:
        pass
    sock.bind(_socket_path(name))
    sock.setblocking(False)
    return sock


claim.locks = []


def messages(sock):
    """The datagrams waiting on a resident process's socket."""
    waiting = []
    try:
        while True:
            waiting.append(sock.recv(4096))
    except BlockingIOError:
        pass
    return waiting
