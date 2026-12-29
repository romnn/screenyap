#!/usr/bin/env bash
# Runs a command in a headless desktop with its portal and a virtual microphone, apart from the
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
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
export PULSE_SERVER=unix:$XDG_RUNTIME_DIR/pulse/native PULSE_SOURCE=microphone.monitor

finish() {
	status=$?
	set +e
	[ $status = 0 ] || tail -n 30 "$logs"/*
	jobs -p | xargs kill
	# A GNOME Shell that hangs does not end by itself.
	for _ in $(seq 50); do
		[ -n "$(jobs -pr)" ] || break
		sleep 0.1
	done
	jobs -pr | xargs --no-run-if-empty kill -KILL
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

	export XDG_CURRENT_DESKTOP=sway SWAYSOCK=$XDG_RUNTIME_DIR/sway.sock
	start_bus
	env -u WAYLAND_DISPLAY WLR_BACKENDS=headless WLR_RENDERER=pixman \
		sway --unsupported-gpu --config /dev/null &>"$logs/sway" &
	await swaymsg "output HEADLESS-1 mode 1280x720 $1"
	swaymsg default_border none
}

# Prints what some JavaScript is in GNOME Shell, once that is a text.
ask_gnome() {
	local reply text="^\(true, '\"(.+)\"'\)$"
	for _ in $(seq 300); do
		if reply=$(gdbus call --timeout 3 --session --dest org.gnome.Shell \
			--object-path /org/gnome/Shell --method org.gnome.Shell.Eval "$1" 2>/dev/null) &&
			[[ $reply =~ $text ]]; then
			echo "${BASH_REMATCH[1]}"
			return
		fi
		sleep 0.2
	done
	echo "GNOME Shell never answered: $1" >&2
	return 1
}

start_gnome() {
	extension=screenyap@romnn.github.io
	mkdir -p "$XDG_DATA_HOME/gnome-shell/"{extensions,modes}
	cp -R "$(dirname "$0")/../crates/screenyap/src/platform/linux/gnome_shell/extension" \
		"$XDG_DATA_HOME/gnome-shell/extensions/$extension"
	# Without the menu that holds the sound settings, whose connection to the X server can block
	# GNOME Shell for good while that X server waits for it.
	printf '{"parentMode": "user", "panel": {"left": ["activities"], "center": ["dateMenu"], "right": []}}' \
		>"$XDG_DATA_HOME/gnome-shell/modes/test.json"

	export XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland
	start_bus
	gsettings set org.gnome.shell enabled-extensions "['$extension']"
	gsettings set org.gnome.desktop.notifications show-banners false
	gsettings set org.gnome.desktop.interface enable-hot-corners false
	XDG_DATA_DIRS=$XDG_DATA_HOME:/usr/local/share:/usr/share gnome-shell --headless --unsafe-mode \
		--mode=test --virtual-monitor 1280x720 --wayland-display "$WAYLAND_DISPLAY" \
		&>"$logs/gnome-shell" &
	ask_gnome "Main.layoutManager._startingUp ? null : 'started'" >/dev/null
	DISPLAY=$(ask_gnome "imports.gi.GLib.getenv('DISPLAY')")
	XAUTHORITY=$(ask_gnome "imports.gi.GLib.getenv('XAUTHORITY')")
	export DISPLAY XAUTHORITY
}

case $desktop in
sway)
	start_sway "$1"
	shift
	;;
gnome) start_gnome ;;
esac

pipewire &>"$logs/pipewire" &
await test -S "$XDG_RUNTIME_DIR/pipewire-0"
wireplumber &>"$logs/wireplumber" &
pipewire-pulse &>"$logs/pipewire-pulse" &
# The microphone hears what is played to this sink, such as the tests' beep.
await pactl load-module module-null-sink sink_name=microphone
ffmpeg -nostdin -v error -f lavfi -i sine=frequency=1000:duration=0.2 "$XDG_RUNTIME_DIR/beep.wav"
await pactl upload-sample "$XDG_RUNTIME_DIR/beep.wav" beep

# The command, such as a build, finds its own files where they always are.
env -u XDG_CONFIG_HOME -u XDG_DATA_HOME "$@"
