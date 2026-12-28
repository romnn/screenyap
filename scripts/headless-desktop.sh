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

start_sway() {
	export SWAYSOCK=$XDG_RUNTIME_DIR/sway.sock
	env -u WAYLAND_DISPLAY WLR_BACKENDS=headless WLR_RENDERER=pixman \
		sway --unsupported-gpu --config /dev/null &>"$logs/sway" &
	await swaymsg "output HEADLESS-1 mode 1280x720 $output"
	swaymsg default_border none

	# Without a chooser the portal shares the only monitor instead of asking which.
	printf '[screencast]\nchooser_type=none\n' >"$XDG_RUNTIME_DIR/portal"
	/usr/libexec/xdg-desktop-portal-wlr --config "$XDG_RUNTIME_DIR/portal" &>"$logs/portal" &
}

# What GNOME Shell answers to some JavaScript, as text for D-Bus.
ask_gnome() {
	gdbus call --timeout 3 --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
		--method org.gnome.Shell.Eval "$1" 2>/dev/null
}

# Starts GNOME Shell and says whether it runs.
try_gnome() {
	gnome-shell --headless --unsafe-mode --virtual-monitor 1280x720 \
		--wayland-display "$WAYLAND_DISPLAY" &>"$logs/gnome-shell" &
	local deadline=$((SECONDS + 15))
	until [ "$(ask_gnome 'Main.layoutManager._startingUp')" = "(true, 'false')" ]; do
		[ $SECONDS -lt $deadline ] || return 1
		sleep 0.2
	done
	sleep 1
	ask_gnome 1 >/dev/null
}

start_gnome() {
	extension=screenyap@romnn.github.io
	mkdir -p "$XDG_DATA_HOME/gnome-shell/extensions"
	cp -R "$(dirname "$0")/../crates/screenyap/src/platform/linux/gnome_shell/extension" \
		"$XDG_DATA_HOME/gnome-shell/extensions/$extension"
	gsettings set org.gnome.shell enabled-extensions "['$extension']"
	gsettings set org.gnome.desktop.notifications show-banners false
	gsettings set org.gnome.desktop.interface enable-hot-corners false

	# GNOME 50 sometimes hangs at its start: its sound settings ask its own X server, which waits
	# for GNOME to answer first.
	for _ in $(seq 10); do
		try_gnome && break
		kill -KILL $!
	done
	for name in DISPLAY XAUTHORITY; do
		export "$name=$(ask_gnome "imports.gi.GLib.getenv('$name')" | cut -d'"' -f2)"
	done
}

# What D-Bus starts, the portal among it, has the environment from here.
case $desktop in
sway)
	output=$1
	shift
	export XDG_CURRENT_DESKTOP=sway
	;;
gnome)
	export XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland
	export XDG_CONFIG_HOME=$XDG_RUNTIME_DIR/config XDG_DATA_HOME=$XDG_RUNTIME_DIR/data
	;;
esac
dbus-daemon --session --nofork --address="$DBUS_SESSION_BUS_ADDRESS" &>"$logs/dbus" &
await test -S "$XDG_RUNTIME_DIR/bus"
pipewire &>"$logs/pipewire" &
await test -S "$XDG_RUNTIME_DIR/pipewire-0"
wireplumber &>"$logs/wireplumber" &
pipewire-pulse &>"$logs/pipewire-pulse" &
await pactl load-module module-null-sink media.class=Audio/Source/Virtual sink_name=microphone
"start_$desktop"

# The command, such as a build, finds its own files where they always are.
env -u XDG_CONFIG_HOME -u XDG_DATA_HOME "$@"
