#!/usr/bin/env bash
# Runs a command in a headless Sway desktop with its portal and a silent microphone, apart from the
# desktop this runs on:
#   scripts/sway-desktop.sh <what Sway's `output` command takes, such as 'scale 1.25'> <command>...
set -euo pipefail
output=$1
shift

# It stays behind, with the logs.
XDG_RUNTIME_DIR=$(mktemp -d)
logs=$XDG_RUNTIME_DIR/logs
mkdir "$logs"
export XDG_RUNTIME_DIR XDG_CURRENT_DESKTOP=sway WAYLAND_DISPLAY=wayland-1
export SWAYSOCK=$XDG_RUNTIME_DIR/sway.sock
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
export PULSE_SERVER=unix:$XDG_RUNTIME_DIR/pulse/native PULSE_SOURCE=microphone

finish() {
	status=$?
	set +e
	[ $status = 0 ] || tail -n 30 "$logs"/*
	jobs -p | xargs kill
	wait
	exit $status
}
trap finish EXIT

# Waits until a command succeeds.
await() {
	for _ in $(seq 200); do
		timeout 5 "$@" &>/dev/null && return
		sleep 0.1
	done
	echo "gave up waiting for: $*" >&2
	return 1
}

# What D-Bus starts, the portal among it, has the environment from above.
dbus-daemon --session --nofork --address="$DBUS_SESSION_BUS_ADDRESS" &>"$logs/dbus" &
env -u WAYLAND_DISPLAY WLR_BACKENDS=headless WLR_RENDERER=pixman \
	sway --unsupported-gpu --config /dev/null &>"$logs/sway" &
await swaymsg "output HEADLESS-1 mode 1280x720 $output"
swaymsg default_border none

await test -S "$XDG_RUNTIME_DIR/bus"
pipewire &>"$logs/pipewire" &
await test -S "$XDG_RUNTIME_DIR/pipewire-0"
wireplumber &>"$logs/wireplumber" &
pipewire-pulse &>"$logs/pipewire-pulse" &
await pactl load-module module-null-sink media.class=Audio/Source/Virtual sink_name=microphone

# Without a chooser the portal shares the only monitor instead of asking which.
printf '[screencast]\nchooser_type=none\n' >"$XDG_RUNTIME_DIR/portal"
/usr/libexec/xdg-desktop-portal-wlr --config "$XDG_RUNTIME_DIR/portal" &>"$logs/portal" &

"$@"
