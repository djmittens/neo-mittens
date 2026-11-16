#!/bin/sh
# try.sh [SECONDS]: opens the Rust board for real, taking the keyboard as the
# board on Super+R does, so its keys can be tried by hand: type, arrows, Tab,
# Return, Escape, a click outside. It runs beside the Python board (its own
# socket) and is stopped after SECONDS (default 45) whatever state it is in,
# so a fault in its key handling cannot hold the keyboard for longer.
here=$(dirname "$(realpath "$0")")
board="$here/../target/release/delos-board"
[ -x "$board" ] || { echo "build it first: cargo build --release (in $here/..)"; exit 1; }
timeout "${1:-45}" "$board" daemon &
sleep 0.8
"$board" show
echo "The board is open and has the keyboard. It will be stopped in ${1:-45} s."
wait
echo "stopped"
