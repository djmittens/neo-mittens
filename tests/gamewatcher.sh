#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
export XDG_CONFIG_HOME=$(mktemp -d)
trap 'rm -f "$XDG_CONFIG_HOME/neo-mittens/local.env"; rmdir "$XDG_CONFIG_HOME/neo-mittens" "$XDG_CONFIG_HOME"' EXIT
mkdir "$XDG_CONFIG_HOME/neo-mittens"
unset GAMEWATCHER_FLEET_URL OBELISK_HOST
check() (
    source <(sed '/^FLEET_NODE=/,$d' scripts/gamewatcher)
    [[ $FLEET_URL == "$1" ]]
)
check ''
cp local.env.example "$XDG_CONFIG_HOME/neo-mittens/local.env"
check https://gateway.example.com/warden/api/fleet/gpu
OBELISK_HOST='' check ''
GAMEWATCHER_FLEET_URL=https://example.com/custom check https://example.com/custom
GAMEWATCHER_FLEET_URL='' check ''
