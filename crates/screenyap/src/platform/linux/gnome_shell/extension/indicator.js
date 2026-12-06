// The recording icon in the top bar, shown while a recording runs; a click asks screenyap to stop
// it.

import Clutter from 'gi://Clutter';
import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';

// The pill's red, so the top bar and the screen show the same mark.
const RED = '#ff3800';

export class Indicator {
    // Adds the icon at the start of the top bar's status area; `onStop` runs on a click.
    constructor(onStop) {
        this._button = new PanelMenu.Button(0.0, 'screenyap', true);
        this._button.add_child(new St.Icon({
            icon_name: 'media-record-symbolic',
            style_class: 'system-status-icon',
            style: `color: ${RED};`,
        }));
        this._button.connect('button-release-event', () => {
            onStop();
            return Clutter.EVENT_STOP;
        });
        this._button.connect('touch-event', (_actor, event) => {
            if (event.type() === Clutter.EventType.TOUCH_END)
                onStop();
            return Clutter.EVENT_STOP;
        });
        Main.panel.addToStatusArea('screenyap-recording', this._button, 0, 'right');
    }

    destroy() {
        this._button.destroy();
    }
}
