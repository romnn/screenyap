// The optional drawing overlay for screenyap recordings on GNOME.
//
// screenyap draws through XWayland without it; with it, the ink lives inside GNOME Shell and
// screenyap can record the focused window.
// screenyap drives it over D-Bus: it begins and ends the overlay with a recording and selects
// the tool while a key chord is held.
// The overlay owns the ink and reports every finished drawing back.

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

import {Service} from './service.js';

export default class ScreenyapExtension extends Extension {
    enable() {
        this._service = new Service();
    }

    disable() {
        this._service?.destroy();
        this._service = null;
    }
}
