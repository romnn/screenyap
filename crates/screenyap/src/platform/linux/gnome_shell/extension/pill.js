// The recording pill: a small dark capsule with a red dot and the elapsed time, at the bottom
// center of the recorded area, under the drawings.

import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import St from 'gi://St';

// How far the capsule sits above the recorded area's bottom edge, in stage pixels.
const MARGIN = 24;
// How often the time is checked, so it turns over close to each whole second.
const TICK_MS = 250;

// The time as M:SS, or H:MM:SS from an hour on.
function label(elapsedUs) {
    const seconds = Math.floor(elapsedUs / 1_000_000);
    const [hours, minutes, rest] = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
    const two = value => String(value).padStart(2, '0');
    return hours > 0 ? `${hours}:${two(minutes)}:${two(rest)}` : `${minutes}:${two(rest)}`;
}

export class Pill {
    // Adds the pill to `layer` for a recording of `area`, or leaves it out when the area is too
    // small to hold it with the widest time below ten hours; `shown` says which.
    constructor(layer, area) {
        this._area = area;
        this._timeout = 0;
        this.actor = new St.BoxLayout({
            reactive: false,
            style: 'background-color: rgba(28, 28, 30, 0.9); border: 1px solid rgba(255, 255, 255, 0.14);'
                + ' border-radius: 20px; height: 40px; padding: 0 16px; spacing: 10px;',
        });
        // A warm red with no blue, which the still search does not take for the ink's pink.
        this.actor.add_child(new St.Widget({
            style: 'background-color: #ff3800; border-radius: 7px; width: 14px; height: 14px;',
            y_align: Clutter.ActorAlign.CENTER,
        }));
        this._label = new St.Label({
            text: '0:00:00',
            style: 'color: #f2f2f7; font-size: 20px; font-weight: 600; font-feature-settings: "tnum";',
            y_align: Clutter.ActorAlign.CENTER,
        });
        this.actor.add_child(this._label);
        layer.add_child(this.actor);
        const [, widest] = this.actor.get_preferred_width(-1);
        const [, height] = this.actor.get_preferred_height(-1);
        this.shown = widest <= area.width && height * 2 <= area.height;
        if (!this.shown) {
            this.actor.destroy();
            return;
        }
        this._started = GLib.get_monotonic_time();
        this._pausedSince = null;
        this._show(label(0));
        this._timeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, TICK_MS, () => {
            if (this._pausedSince !== null)
                return GLib.SOURCE_CONTINUE;
            const shown = label(GLib.get_monotonic_time() - this._started);
            if (shown !== this._label.text)
                this._show(shown);
            return GLib.SOURCE_CONTINUE;
        });
    }

    // Stops the clock while the recording is cut, or starts it again where it stopped, so the
    // pill shows the video's time.
    setPaused(paused) {
        const now = GLib.get_monotonic_time();
        if (paused && this._pausedSince === null) {
            this._pausedSince = now;
        } else if (!paused && this._pausedSince !== null) {
            this._started += now - this._pausedSince;
            this._pausedSince = null;
        }
    }

    destroy() {
        if (this._timeout) {
            GLib.source_remove(this._timeout);
            this._timeout = 0;
        }
        if (this.shown)
            this.actor.destroy();
        this.shown = false;
    }

    _show(text) {
        this._label.text = text;
        const [, width] = this.actor.get_preferred_width(-1);
        const [, height] = this.actor.get_preferred_height(-1);
        const {x, y, width: areaWidth, height: areaHeight} = this._area;
        this.actor.set_position(Math.round(x + (areaWidth - width) / 2), Math.round(y + areaHeight - height - MARGIN));
    }
}
