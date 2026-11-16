#!/usr/bin/env bash
# run.sh - run a shell command from a wofi prompt.
#
# The commands run before are offered as entries, newest first: pick one, or
# type a new one and press Return.
set -euo pipefail
trap 'exit 0' INT

history="${XDG_CACHE_HOME:-$HOME/.cache}/wofi-run-history"
touch "$history"

cmd=$(tac "$history" | wofi-menu --dmenu --prompt "RUN" --width 800 --cache-file /dev/null) || exit 0
[ -n "${cmd:-}" ] || exit 0

# Move the command to the end of the history, which keeps the last 200.
{ grep -vxF -- "$cmd" "$history" || true; printf '%s\n' "$cmd"; } | tail -n 200 > "$history.new"
mv "$history.new" "$history"

if command -v uwsm-app >/dev/null 2>&1; then
  exec uwsm-app -- sh -c "$cmd"
fi
exec sh -c "$cmd"
