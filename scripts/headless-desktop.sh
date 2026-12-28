#!/usr/bin/env bash
# Runs a command in a headless desktop with its portal and a silent microphone, apart from the
# desktop this runs on:
#   scripts/headless-desktop.sh sway <what Sway's `output` command takes, such as 'scale 1.25'> <command>...
#   scripts/headless-desktop.sh gnome <command>...
set -euo pipefail
desktop=$1
shift

# It stays behind, with the logs.
XDG_RUNTIME_DIR=$(mktemp -d)
logs=$XDG_RUNTIME_DIR/logs
mkdir "$logs"
export XDG_RUNTIME_DIR WAYLAND_DISPLAY=wayland-1
export XDG_CONFIG_HOME=$XDG_RUNTIME_DIR/config XDG_DATA_HOME=$XDG_RUNTIME_DIR/data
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

# Starts the message bus, and with it whatever is asked for over it, such as the portal.
start_bus() {
	dbus-daemon --session --nofork --address="$DBUS_SESSION_BUS_ADDRESS" &>"$logs/dbus" &
	await test -S "$XDG_RUNTIME_DIR/bus"
}

start_sway() {
	# Without a chooser the portal shares the only monitor instead of asking which.
	mkdir -p "$XDG_CONFIG_HOME/xdg-desktop-portal-wlr"
	printf '[screencast]\nchooser_type=none\n' >"$XDG_CONFIG_HOME/xdg-desktop-portal-wlr/config"

	start_bus
	env -u WAYLAND_DISPLAY WLR_BACKENDS=headless WLR_RENDERER=pixman \
		sway --unsupported-gpu --config /dev/null &>"$logs/sway" &
	await swaymsg "output HEADLESS-1 mode 1280x720 $output"
	swaymsg default_border none
}

# What GNOME Shell answers to some JavaScript, as text for D-Bus.
ask_gnome() {
	gdbus call --timeout 3 --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
		--method org.gnome.Shell.Eval "$1" 2>/dev/null
}

start_gnome() {
	extension=screenyap@romnn.github.io
	mkdir -p "$XDG_DATA_HOME/gnome-shell/"{extensions,modes}
	cp -R "$(dirname "$0")/../crates/screenyap/src/platform/linux/gnome_shell/extension" \
		"$XDG_DATA_HOME/gnome-shell/extensions/$extension"
	# Without the menu for the sound, which asks the X server for settings while that one still waits
	# for GNOME, so that GNOME 50 often hangs at its start.
	printf '{"parentMode": "user", "panel": {"left": ["activities"], "center": ["dateMenu"], "right": []}}' \
		>"$XDG_DATA_HOME/gnome-shell/modes/test.json"

	start_bus
	gsettings set org.gnome.shell enabled-extensions "['$extension']"
	gsettings set org.gnome.desktop.notifications show-banners false
	gsettings set org.gnome.desktop.interface enable-hot-corners false
	XDG_DATA_DIRS=$XDG_DATA_HOME:/usr/local/share:/usr/share gnome-shell --headless --unsafe-mode \
		--mode=test --virtual-monitor 1280x720 --wayland-display "$WAYLAND_DISPLAY" \
		&>"$logs/gnome-shell" &
	for _ in $(seq 300); do
		[ "$(ask_gnome 'Main.layoutManager._startingUp')" = "(true, 'false')" ] && break
		sleep 0.2
	done
	for name in DISPLAY XAUTHORITY; do
		export "$name=$(ask_gnome "imports.gi.GLib.getenv('$name')" | cut -d'"' -f2)"
	done
}

case $desktop in
sway)
	output=$1
	shift
	export XDG_CURRENT_DESKTOP=sway
	;;
gnome) export XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland ;;
esac
"start_$desktop"

pipewire &>"$logs/pipewire" &
await test -S "$XDG_RUNTIME_DIR/pipewire-0"
wireplumber &>"$logs/wireplumber" &
pipewire-pulse &>"$logs/pipewire-pulse" &
await pactl load-module module-null-sink media.class=Audio/Source/Virtual sink_name=microphone

# The command, such as a build, finds its own files where they always are.
env -u XDG_CONFIG_HOME -u XDG_DATA_HOME "$@"
