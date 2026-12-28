#!/usr/bin/env bash
# Runs a command in a headless Sway desktop with its portal and a silent microphone, none of which
# touches the desktop this runs on:
#   scripts/sway-desktop.sh <what Sway's `output` command takes, such as 'scale 1.25'> <command>...
set -euo pipefail

if [ "${1-}" != --in-session ]; then
	XDG_RUNTIME_DIR=$(mktemp -d)
	export XDG_RUNTIME_DIR XDG_CURRENT_DESKTOP=sway
	export SWAYSOCK=$XDG_RUNTIME_DIR/sway.sock WAYLAND_DISPLAY=wayland-1
	# The portal starts with the environment that D-Bus has from here.
	exec dbus-run-session -- "$0" --in-session "$@"
fi
output=$2
shift 2

logs=$XDG_RUNTIME_DIR/logs
mkdir "$logs"
finish() {
	status=$?
	[ $status = 0 ] || tail -n 30 "$logs"/*
	jobs -p | xargs kill
	exit $status
}
trap finish EXIT

await() {
	timeout 20 sh -c "until $1; do sleep 0.1; done"
}

env -u WAYLAND_DISPLAY WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman \
	sway --unsupported-gpu --config /dev/null &>"$logs/sway" &
await 'swaymsg --type get_version >/dev/null 2>&1'
# shellcheck disable=SC2086 # each setting is an argument of its own
swaymsg output HEADLESS-1 mode 1280x720 $output
swaymsg default_border none

pipewire &>"$logs/pipewire" &
await '[ -S "$XDG_RUNTIME_DIR/pipewire-0" ]'
wireplumber &>"$logs/wireplumber" &
pipewire-pulse &>"$logs/pipewire-pulse" &
await 'pactl info >/dev/null 2>&1'
pactl load-module module-null-sink media.class=Audio/Source/Virtual sink_name=microphone
# WirePlumber takes a default only once it has started.
await 'pactl set-default-source microphone 2>/dev/null'
await '[ "$(pactl get-default-source)" = microphone ]'

# Without a chooser the portal shares the only monitor instead of asking which.
printf '[screencast]\nchooser_type=none\n' >"$XDG_RUNTIME_DIR/portal"
/usr/libexec/xdg-desktop-portal-wlr --config "$XDG_RUNTIME_DIR/portal" &>"$logs/portal" &

"$@"
