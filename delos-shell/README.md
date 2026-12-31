# delos-shell

The Super+R board: open windows, apps and actions as tiles, with a telemetry
wing on each side: this machine on the left, and on the right what in the
obelisk fleet waits on you and who is at work. One binary, `delos-board`.

    delos-board [show]        open the board, or close it if it is open
    delos-board show QUERY    open it with QUERY already typed
    delos-board open QUERY    open what QUERY selects, without showing the board
    delos-board daemon        run the board's process without showing it
    delos-board goto PID      bring the Claude session with this process to the front
    delos-board sources       say how each way into the fleet answers
    delos-board help          all of them

A resident process owns the board; the other commands send it a message over
`$XDG_RUNTIME_DIR/delos-board.sock`, and become the process if there is none.
`hypr/hyprland.lua` starts it at login and binds the key. Its layer's namespace
is `launcher`, which the compositor's rules go by.

## Build

    cargo build --release      # needs gtk4 (4.14 or later) and gtk4-layer-shell
    cargo test --release

`powerplant/delos-board` is a link to the release binary, which puts it on PATH;
`bootstrap.sh` and the ansible role `delos_board` build it. After a build the
running board is still the old one. To replace it:

    systemctl --user stop 'app-Hyprland-delos*board-*.scope'
    hyprctl dispatch 'hl.dsp.exec_cmd("uwsm-app -- delos-board daemon")'

The palette is read from `../delos/palette.css` of this checkout (or the file
`DELOS_PALETTE` names).

## Layout

| File | What |
|---|---|
| `src/main.rs` | the commands |
| `src/board.rs` | the board: its widgets, its stylesheet, its sizes per monitor, opening and closing, the keys |
| `src/matching.rs` | how a query picks tiles and how the selection moves |
| `src/unroll.rs` | how a panel comes on screen and goes: strip first, then the rest from under it |
| `src/wing.rs` | the wing widget, the pointer on it, the marks that live, and what feeds the two wings |
| `src/arrival.rs` | the order and the times in which a wing's instruments assemble |
| `src/draw.rs` | the host panel, and the pieces both panels share |
| `src/fleet.rs` | the fleet panel |
| `src/ink.rs` | the drawing vocabulary over a GTK snapshot: type, blocks, rings, paths, the pixel grid |
| `src/state.rs` | the data the panels show |
| `src/telemetry.rs` | where that data comes from: /proc, nvidia-smi, the Claude sessions, the fleet |
| `src/obelisk.rs` | the ways into the fleet, and the sign-in |
| `src/session.rs` | going to a Claude session: its tmux pane, its terminal's window |
| `src/delos.rs` | the palette, the panel frame, the resident process's socket |
| `scenes/` | canned data for the off-screen renders |
| `tools/` | a test copy that runs beside the real board, and a reader for GTK's frame log |

## Where the fleet's data comes from

Optional `~/.config/neo-mittens/local.env` (respects `XDG_CONFIG_HOME`, mode
600): see [example](../local.env.example). Literal `KEY=value`, no secrets.
Environment wins, even empty. Restart after edits.

Both programs use `OBELISK_HOST` (DNS name). Without it, local features only.
Gamewatcher's `GAMEWATCHER_FLEET_URL` overrides the endpoint; empty disables
holds. The board matches `tailscale status` for dispatch and queues. Optional
`FOREMAN_CONFIG` points to TOML naming the loopback listener and token file;
`FOREMAN_DOOR` selects a local socket for health before gateway fallback.

Signing in takes no password and no browser: the tailnet's identity provider
knows this machine by its address. The cookie it ends in stays in memory, and
is got again when it is no longer taken. It may do at dispatch whatever its
owner may, so this program sends nothing but GETs.

A source that does not answer is listed among the things that wait, as DOWN,
and the rest is shown all the same. `delos-board sources` tries each.

## What GTK does with the drawing, and what the design does about it

Read from GTK 4.24's `gsk/gpu` and then measured on a 240 Hz monitor.

- **Rectangles, borders (also round), text and textures** are drawn by the GPU
  directly. Circles are round borders here, not paths.
- **A filled or stroked path** is rasterised by cairo on the CPU into a mask,
  uploaded and kept, keyed on the path object; the GPU then colours it. So a
  path costs something when it is new, which is when a panel's data changes.
  It also costs that again **whenever the clip over it changes**: drawing the
  charts on with a moving clip made every other frame late. So a wing arrives
  as two textures of itself (finished, and its line work), made once, and is
  render nodes again when it stands (opening: 205 frames a second before, 238
  after).
- **A subtree under a rotation** is drawn into an off-screen image first. Fine
  a few times a frame; the dial's cells and the knob are put into their turned
  coordinates instead.
- **`backdrop-filter: blur()` is the expensive thing.** GTK tells the
  compositor to frost the glass, and also draws that blur itself, over the
  whole of the widget that asks for it, whenever anything in that widget is
  drawn again. For a wing that was 10 to 20 ms a frame. So the glass is an
  empty widget of its own behind each panel (`.delos-glass`), it is switched
  on only once everything has arrived, and what moves on a wing afterwards
  (the knob, the blinking marks) is a small widget of its own.
- **The first drawing** has the GPU's programs compiled, 70 ms and more. The
  daemon draws both wings once, unseen, when it starts.
- **Type at a size between whole pixels** can lose its top row (Saira at
  14.3 px does), so the board's type is made larger in whole pixels.

## Trying it without touching the real board

Nothing here sends keys. A test copy never takes the keyboard.

    DELOS_BOARD_TEST=1       never take the keyboard
    DELOS_BOARD_MONITOR=DP-4 stand on that monitor whatever has the focus
    DELOS_BOARD_SHOT=1       opaque glass on an opaque ground, for photographs
    DELOS_BOARD_MOTION=8     stretch every time eightfold, to study the motion
    DELOS_BOARD_TIMING=1     say on stderr how long drawing and opening steps take

`tools/twin.sh` wraps those: its own runtime directory, stand-ins for hyprctl
and uwsm-app, and `frames`, which opens and closes the copy with
`GDK_DEBUG=frames` and reports the pacing. `try` is the exception: it takes the
keyboard, for trying the keys by hand, and lets go of it after 45 seconds.

    sh tools/twin.sh frames 4
    sh tools/twin.sh shot /tmp/board.png fire

Off screen, with nothing shown at all:

    delos-board render OUT.png scenes/day.json            # both wings from canned data
    delos-board render OUT.png scenes/crowded.json lines  # their line work alone
    delos-board render OUT.png scenes/day.json 130        # 130 ms into their arrival
    delos-board render OUT.png scenes/day.json full 1.3   # at the size they have on the G9
