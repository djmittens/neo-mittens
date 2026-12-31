#!/bin/sh
# twin.sh start|stop|run ARGS...|frames [CYCLES]|shot OUT.png [QUERY]|mem|try [SECONDS]
#
# A test copy of the board that can run beside the real one: its own runtime
# directory (own socket and lock, so the real key never reaches it), stand-ins
# for hyprctl and uwsm-app first on PATH (no windows listed, nothing really
# launched; what it would have run is logged), never taking the keyboard, and
# pinned to one monitor (TWIN_MONITOR, default the one with the focus when it
# starts). No keys are ever sent to it.
#
#   frames  opens and closes it CYCLES times with GTK's frame log on, and
#           reports the pacing (tools/frames.py)
#   shot    photographs the board alone: its glass and the ground behind it
#           are made opaque first, so nothing of the desktop is in the picture
#   try     opens a copy that does take the keyboard and does list the real
#           windows and start the real things, to try its keys by hand; stopped
#           after SECONDS (default 45), so a fault in its key handling cannot
#           hold the keyboard for longer
#
# Whoever calls this must not spell the copy's path on the command line:
# `stop` finds it with pkill -f.
here=$(dirname "$(realpath "$0")")
T="${TMPDIR:-/tmp}/delos-board-twin"
real_runtime=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
monitor=${TWIN_MONITOR:-$(hyprctl monitors -j | jq -r '.[] | select(.focused) | .name')}
twin() {
  XDG_RUNTIME_DIR="$real_runtime/delos-board-twin" WAYLAND_DISPLAY="$real_runtime/${WAYLAND_DISPLAY:-wayland-1}" \
    XDG_CACHE_HOME="$T/cache" PATH="$T/fake:$PATH" DELOS_BOARD_TEST=1 DELOS_BOARD_MONITOR="$monitor" "$@"
}
stop() { pkill -f 'delos-board-twin/delos-boar[d]'; sleep 0.3; }
start() {
  stop
  mkdir -p "$T/cache" "$T/fake" "$real_runtime/delos-board-twin"; chmod 700 "$real_runtime/delos-board-twin"
  printf '#!/bin/sh\ncase "$1" in clients|monitors) echo "[]";; *) echo "hyprctl $*" >> "%s/actions.log";; esac\n' "$T" > "$T/fake/hyprctl"
  printf '#!/bin/sh\necho "uwsm-app $*" >> "%s/actions.log"\n' "$T" > "$T/fake/uwsm-app"
  chmod +x "$T/fake/hyprctl" "$T/fake/uwsm-app"
  cp "$here/../target/release/delos-board" "$T/delos-board"
  : > "$T/twin.log"
  twin setsid -f "$T/delos-board" daemon >> "$T/twin.log" 2>&1
  sleep 1.5
  pgrep -f 'delos-board-twin/delos-boar[d]' > /dev/null && echo "twin up" || echo "twin DOWN"
  grep -v '^$' "$T/twin.log" | head -8
}
case "$1" in
  start) start ;;
  stop) stop ;;
  run) shift; twin "$T/delos-board" "$@" ;;
  mem) grep -E '^(Rss|Pss_Anon):' "/proc/$(pgrep -f 'delos-board-twin/delos-boar[d] daemon')/smaps_rollup" ;;
  frames)
    cycles=${2:-3}
    GDK_DEBUG=frames start > /dev/null
    sleep 5
    i=0
    while [ "$i" -lt "$cycles" ]; do
      echo "MARK open $i $(date +%s.%N)" >> "$T/twin.log"; twin "$T/delos-board" show; sleep 1.6
      echo "MARK close $i $(date +%s.%N)" >> "$T/twin.log"; twin "$T/delos-board" show; sleep 1.0
      i=$((i + 1))
    done
    stop
    python3 "$here/frames.py" "$T/twin.log"
    ;;
  shot)
    DELOS_BOARD_SHOT=1 start > /dev/null
    twin "$T/delos-board" show ${3:+"$3"}
    sleep 1.2
    geo=$(hyprctl layers -j | jq -r '[.. | objects | select(.namespace? == "launcher")][0] | "\(.x),\(.y) \(.w)x\(.h)"')
    grim -g "$geo" "$2" && echo "saved $2 ($geo)"
    twin "$T/delos-board" show
    sleep 0.4
    stop
    ;;
  try)
    mkdir -p "$T" "$real_runtime/delos-board-twin"; chmod 700 "$real_runtime/delos-board-twin"
    cp "$here/../target/release/delos-board" "$T/delos-board"
    XDG_RUNTIME_DIR="$real_runtime/delos-board-twin" WAYLAND_DISPLAY="$real_runtime/${WAYLAND_DISPLAY:-wayland-1}" \
      timeout "${2:-45}" "$T/delos-board" show
    ;;
  *) sed -n 2,21p "$0" ;;
esac
