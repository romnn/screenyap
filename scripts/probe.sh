#!/usr/bin/env bash
# Runs both stories again and again, and then with each of the two planted bugs.
T=$(ls -t $(find target/release -name 'takes-*' -type f -perm -u+x) | head -1)
story() {
	echo "PROBE == $1: $2"
	env $1 "$T" --test-threads 1 --nocapture "$2" >/tmp/out 2>&1
	echo "PROBE exit $?"
	grep -a 'PROBE\|the video beeps from\|the ink is\|no ink\|panicked' /tmp/out | cut -c1-300
}
for i in $(seq 8); do story PROBE=none a_screen_recording; story PROBE=none an_area_recording; done
story PROBE_SHIFT=3 an_area_recording
story PROBE_SHIFT=-3 an_area_recording
story PROBE_LATE=250 a_screen_recording
story PROBE_LATE=-250 a_screen_recording
exit 0
