#!/usr/bin/env bash
# Draws the drawer for a snapshot into a PNG without a desktop: under GTK's
# broadway backend, on a private bus, with a runtime directory and a config
# of its own (the example config, so the Lights tab has lights and presets).
# Broadway listens on a socket in there, never on the network.
#
#   python3 tools/sample.py > /tmp/snap.json
#   tools/shot.sh out.png /tmp/snap.json [devices|drives|lights|pair|log|unlock]
#
# BOARD names another coupler-board, CONFIG another config.toml,
# SCALE=default|comfort|large, THEME_CSS=/path/to/theme.css.
set -euo pipefail
out=$(realpath -m "$1"); snap=$(realpath "$2"); tab=${3:-devices}
here=$(cd "$(dirname "$0")/.." && pwd)
board=${BOARD:-$here/target/debug/coupler-board}
root=$(mktemp -d /tmp/coupler-shot.XXXXXX)
trap 'kill "${pid:-}" 2>/dev/null || true; rm -rf "$root"' EXIT
mkdir -p "$root/rt" "$root/config/coupler" "$root/config/bar-anchor" "$root/state/lamproom"
chmod 700 "$root/rt"
cp "${CONFIG:-$here/packaging/examples/config.toml}" "$root/config/coupler/config.toml"
if [[ -n "${SCALE:-}" ]]; then
  printf 'scale = "%s"\n' "$SCALE" > "$root/config/bar-anchor/config.toml"
fi
if [[ -n "${THEME_CSS:-}" ]]; then
  cp "$THEME_CSS" "$root/config/bar-anchor/style.css"
  cp "$THEME_CSS" "$root/state/lamproom/palette.css"
fi
if [[ -n "${BAR_ANCHOR_STYLE:-}" ]]; then
  cp "$BAR_ANCHOR_STYLE" "$root/config/bar-anchor/style.css"
fi
export XDG_RUNTIME_DIR=$root/rt XDG_CONFIG_HOME=$root/config XDG_STATE_HOME=$root/state
export COUPLER_RUNTIME_DIR=$root/rt/coupler COUPLER_CONFIG_DIR=$root/config/coupler COUPLER_STATE_DIR=$root/state
env -u WAYLAND_DISPLAY -u DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE gtk4-broadwayd --unixsocket "$root/rt/http.sock" :9 > /dev/null 2>&1 &
pid=$!
for _ in $(seq 50); do [[ -S $root/rt/broadway10.socket ]] && break; sleep 0.1; done
env -u WAYLAND_DISPLAY -u DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE \
  GDK_DEBUG=no-portals GIO_USE_VFS=local GDK_BACKEND=broadway BROADWAY_DISPLAY=:9 GSETTINGS_BACKEND=memory \
  timeout 30 dbus-run-session -- "$board" --shot "$out" "$snap" "$tab"
