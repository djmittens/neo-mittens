# delos-shell

The Super+R board in Rust: open windows, apps and actions as tiles, with a
telemetry wing on each side. It is a port of `powerplant/launcher`,
`telemetry.py`, `telemetry_draw.py` and `delos.py`, with the wings drawn by
the GPU instead of as CPU pictures. One binary, `delos-board`.

    delos-board [show]        open the board, or close it if it is open
    delos-board show QUERY    open it with QUERY already typed
    delos-board open QUERY    open what QUERY selects, without showing the board
    delos-board daemon        run the board's process without showing it

A resident process owns the board; the other commands send it a message over
`$XDG_RUNTIME_DIR/delos-board.sock`, and become the process if there is none.
The layer's namespace is `launcher`, the Python board's, so the compositor's
rules for that apply to both. The socket's name differs, so both can run.

## Build

    cargo build --release      # needs gtk4 (4.14 or later) and gtk4-layer-shell
    cargo test --release       # the query matching and the selection's steps

The palette is read from `../delos/palette.css` of this checkout (or the file
`DELOS_PALETTE` names).

## Layout

| File | What |
|---|---|
| `src/main.rs` | the commands |
| `src/board.rs` | the board: its widgets, its stylesheet, opening and closing, the keys |
| `src/matching.rs` | how a query picks tiles and how the selection moves |
| `src/wing.rs` | the wing widget, its arrival, the marks that live, and what feeds the two wings |
| `src/draw.rs` | the two panels, drawn from plain data |
| `src/ink.rs` | the drawing vocabulary over a GTK snapshot: type, blocks, rings, paths |
| `src/state.rs` | the data the panels show |
| `src/telemetry.rs` | where that data comes from: /proc, nvidia-smi, the Claude sessions, the fleet |
| `src/delos.rs` | the palette, the panel frame and how it is built, the resident process's socket |
| `scenes/` | canned data for the off-screen renders |
| `tools/` | a test copy that runs beside the real board, and a reader for GTK's frame log |

## What GTK does with the drawing, and what the design does about it

Read from GTK 4.24.1's `gsk/gpu` and then measured on a 240 Hz monitor.

- **Rectangles, borders (also round), text and textures** are drawn by the GPU
  directly. Circles are round borders here, not paths.
- **A filled or stroked path** is rasterised by cairo on the CPU into a mask,
  uploaded and kept, keyed on the path object; the GPU then colours it. So a
  path costs something when it is new, which is when a panel's data changes.
- **A subtree under a rotation** is drawn into an off-screen image first. Fine
  a few times a frame; the knob's turn is put into its coordinates instead.
- **Baking a panel into a texture** (`gsk_renderer_render_texture`) gives a
  dmabuf texture whose first use in a frame cost 8 to 15 ms here, so the wings
  keep render nodes, one set per part, and append those.
- **`backdrop-filter: blur()` is the expensive thing.** GTK tells the
  compositor to frost the glass, and also draws that blur itself, over the
  whole of the widget that asks for it, whenever anything in that widget is
  drawn again. For a wing that was 10 to 20 ms a frame. So the glass is an
  empty widget of its own behind each panel (`.delos-glass`), it is switched
  on only once everything has arrived, and what moves on a wing afterwards
  (the knob, the blinking marks) is a small widget of its own.

## Trying it without touching the real board

Nothing here sends keys. A test copy never takes the keyboard.

    DELOS_BOARD_TEST=1       never take the keyboard
    DELOS_BOARD_MONITOR=DP-2 stand on that monitor whatever has the focus
    DELOS_BOARD_SHOT=1       opaque glass on an opaque ground, for photographs
    DELOS_BOARD_MOTION=8     stretch every time eightfold, to study the motion
    DELOS_BOARD_TIMING=1     say on stderr how long drawing and opening steps take

`tools/twin.sh` wraps those: its own runtime directory, stand-ins for hyprctl
and uwsm-app, and `frames`, which opens and closes the copy with
`GDK_DEBUG=frames` and reports the pacing.

    sh tools/twin.sh frames 4
    sh tools/twin.sh shot /tmp/board.png fire

Off screen, with nothing shown at all:

    delos-board render OUT.png scenes/day.json          # both wings from canned data
    delos-board render OUT.png scenes/bad.json lines    # their line work alone
    delos-board measure                                 # the widths Pango gives a few strings

The render is laid out like the Python reference render, so the two can be
compared pixel for pixel; they differ only in the softness of edges.

## Differences from the Python board

- The wings arrive part by part, line work first; the Python board shows each
  as one picture.
- The glass frosts when everything has arrived (about 230 ms), not when the
  frames stand (160 ms).
- The dial's knob turns to a new busiest core over 220 ms, and only the live
  marks are drawn again when they blink (`LIVE_MOTION` in `wing.rs` switches
  both off).
- A timer of an earlier opening does nothing to a later one.
