#!/usr/bin/env bash
# probe.sh <rounds>: records 25 s beside a program that writes all the time, with and without the
# sync and the queue in turns, and says which pictures each video lacks.
set -u
T=$(ls -t $(find target/release -name 'takes-*' -type f -perm -u+x) | head -1)
export SCREENYAP_TEST_KEYBOARD=1 TMPDIR=$HOME/cut
mac() { [ "$(uname)" = Darwin ]; }
if ! mac; then disk=/dev/$(lsblk -no pkname "$(findmnt -no SOURCE /)" | head -1); echo "disk $disk"; fi
slow() { mac || sudo systemctl set-property --runtime slow.slice "IOWriteBandwidthMax=$1" "IOWriteIOPSMax=$2"; }
end() { pkill -KILL -f "$T"; pkill -KILL -x screenyap; mac || sudo systemctl stop cut noise 2>/dev/null; mac || sudo systemctl reset-failed 2>/dev/null; pkill -KILL -x dd; }
for round in $(seq "$1"); do for v in neither sync queue both; do
	if mac; then case $v in queue | both) continue ;; esac; fi
	env=()
	case $v in sync | both) env+=(PROBE_SYNC=1) ;; esac
	case $v in queue | both) env+=(PROBE_QUEUE=1) ;; esac
	rm -rf "$TMPDIR" "$HOME/noise"; mkdir "$TMPDIR"; : >"$HOME/cut.log"
	if mac; then
		env "${env[@]+"${env[@]}"}" "$T" --test-threads 1 cut_off --nocapture >"$HOME/cut.log" 2>&1 &
	else
		sudo systemd-run --quiet --slice=slow.slice --unit=cut --uid="$(id -u)" --gid="$(id -g)" --setenv=HOME="$HOME" --setenv=PATH="$PATH" --setenv=TMPDIR="$TMPDIR" --setenv=SCREENYAP_TEST_KEYBOARD=1 "${env[@]/#/--setenv=}" --working-directory="$PWD" \
			bash -c "scripts/headless-desktop.sh sway 'render_bit_depth 10' $PWD/$T --test-threads 1 cut_off --nocapture > $HOME/cut.log 2>&1"
	fi
	for _ in $(seq 100); do grep -q 'drawing finished' "$HOME/cut.log" && break; sleep 0.3; done
	noise="while true; do dd if=/dev/zero of=$HOME/noise bs=1048576 count=200 2>/dev/null; sync; done"
	if mac; then bash -c "$noise" & noisy=$!; else sudo systemd-run --quiet --slice=slow.slice --unit=noise bash -c "$noise"; fi
	slow "${disk:-} 8M" "${disk:-} 80"
	sleep 25
	slow "" ""
	F=$(find "$TMPDIR" -name recording.mp4 | head -1)
	mac && kill "$noisy" 2>/dev/null
	end; sleep 1
	echo "PROBE $v | $(ffprobe -v error -show_entries packet=pts_time -select_streams v -of csv=p=0 "$F" 2>/dev/null | sort -g | python3 -c '
import sys
t = [float(x.strip(",\n")) for x in sys.stdin if x.strip(",\n")]
gaps = [b - a for a, b in zip(t, t[1:]) if b - a > 0.025]
print(f"{t[-1]:.1f} s, {round(t[-1] * 60) + 1 - len(t)} pictures missing, longest gap {max(gaps, default=0) * 1000:.0f} ms" if t else "no video")') | syncs $(grep -ao 'PROBE synced in [0-9]*' "$HOME/cut.log" | grep -o '[0-9]*$' | sort -n | awk '{a[NR]=$1} END{print NR+0 ", middle " a[int((NR+1)/2)]+0 " ms, longest " a[NR]+0 " ms"}')"
done; done
