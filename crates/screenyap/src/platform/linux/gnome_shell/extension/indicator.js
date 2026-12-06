// The recording icon in the top bar, shown while a recording runs; a click asks screenyap to stop
// it.

import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';

// The pill's red, so the top bar and the screen show the same mark.
const RED = '#ff3800';

export class Indicator {
    // Adds the icon at the start of the top bar's status area; `onStop` runs on a click.
    constructor(onStop) {
        this._item = new PanelMenu.Button(0.0, 'screenyap', true);
        // A button reports a primary click or a tap only, not a press dragged off it.
        const button = new St.Button({
            child: new St.Icon({
                icon_name: 'media-record-symbolic',
                style_class: 'system-status-icon',
                style: `color: ${RED};`,
            }),
            button_mask: St.ButtonMask.ONE,
        });
        button.connect('clicked', () => onStop());
        this._item.add_child(button);
        Main.panel.addToStatusArea('screenyap-recording', this._item, 0, 'right');
    }

    destroy() {
        this._item.destroy();
    }
}
