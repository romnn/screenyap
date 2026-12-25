// The drawing layer above everything on the stage, and what the pointer does on it.

import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';

import {Pill} from './pill.js';
import {Stroke} from './stroke.js';

const PRIMARY_BUTTON = 1;
const SECONDARY_BUTTON = 3;
const BUTTONS_MASK = Clutter.ModifierType.BUTTON1_MASK | Clutter.ModifierType.BUTTON2_MASK |
    Clutter.ModifierType.BUTTON3_MASK;
const BUTTONS_UP_POLL_MS = 16;

export class Overlay {
    // Shows the drawing layer, and the recording pill for a recording of `area` if it holds one.
    constructor(style, area, onFinished) {
        this._style = style;
        this._onFinished = onFinished;
        this._strokes = [];
        // Whether ink was cleared or erased since the last finished drawing.
        this._inkRemoved = false;
        this._tool = null;
        // What the primary button does from its press to its release, whatever the keys do: it
        // draws `stroke`, erases on from `erasingFrom`, or with neither only keeps the pointer.
        // `grows` is whether every change of the keys since the press added one.
        this._drag = null;
        this._grab = null;
        this._buttonsUpWait = 0;

        this._layer = new Clutter.Actor({reactive: false});
        this._fitStage();
        Main.layoutManager.uiGroup.add_child(this._layer);
        // The pill is the layer's first child, so every stroke draws above it.
        this._pill = new Pill(this._layer, area);
        this._monitorsChangedId = Main.layoutManager.connect('monitors-changed', () => this._fitStage());
        this._layer.connect('button-press-event', (_actor, event) => this._onPress(event));
        this._layer.connect('motion-event', (_actor, event) => this._onMotion(event));
        this._layer.connect('button-release-event', (_actor, event) => this._onRelease(event));
    }

    // Uses `tool`, whose keys a drag in progress was not begun with, or none.
    setTool(tool) {
        if (this._drag)
            this._drag.grows = false;
        this._useTool(tool);
    }

    _useTool(tool) {
        this._tool = tool;
        if (tool) {
            // Stay above chrome added since the recording began, such as a notification.
            Main.layoutManager.uiGroup.set_child_above_sibling(this._layer, null);
            this._takePointerWhenButtonsUp();
        } else if (!this._drag) {
            // A drag in progress keeps the pointer until its button is released.
            this._setReactive(false);
        }
    }

    // Puts the tool away at once, with a drag in progress finished where it is, and returns the
    // drawing that made, or null.
    finishDrawing() {
        this._tool = null;
        const drawing = this._finishDrag();
        this._setReactive(false);
        return drawing;
    }

    // Goes on with `tool` once a key was added to the last tool's: a stroke in progress becomes
    // this tool's from where it started, and an erase ends, since what it took is gone.
    growTool(tool) {
        this._useTool(tool);
        const drag = this._drag;
        if (drag && tool !== 'eraser')
            drag.erasingFrom = null;
        if (!drag?.stroke || !drag.grows)
            return;
        if (tool === 'eraser') {
            drag.erasingFrom = drag.stroke.points.at(-1);
            drag.stroke.actor.destroy();
            drag.stroke = null;
            this._erase(drag.erasingFrom, drag.erasingFrom);
        } else {
            drag.stroke.reshape(tool);
        }
    }

    // Whether the recording pill shows.
    get showsPill() {
        return this._pill.shown;
    }

    // Hides the drawings and the pill without forgetting them, or shows them again.
    setHidden(hidden) {
        this._pill.setPaused(hidden);
        this._layer.visible = !hidden;
    }

    // Removes the recording pill once the recording stops, and leaves the drawings.
    hidePill() {
        this._pill.destroy();
    }

    destroy() {
        if (this._buttonsUpWait)
            GLib.source_remove(this._buttonsUpWait);
        this._pill.destroy();
        this._setReactive(false);
        Main.layoutManager.disconnect(this._monitorsChangedId);
        this._layer.destroy();
    }

    _fitStage() {
        this._layer.set_position(0, 0);
        this._layer.set_size(global.stage.width, global.stage.height);
    }

    // A drag that began in an app before the chord stays the app's, so with a button held the
    // layer takes the pointer only once every button is up.
    // Mutter hands that drag's events to the app without the shell seeing them, so the layer
    // reads the buttons' state until they are up.
    _takePointerWhenButtonsUp() {
        if (this._layer.reactive || this._buttonsUpWait)
            return;
        if (!buttonsDown()) {
            this._setReactive(true);
            return;
        }
        this._buttonsUpWait = GLib.timeout_add(GLib.PRIORITY_DEFAULT, BUTTONS_UP_POLL_MS, () => {
            // A tool put away, or hidden, takes nothing.
            if (this._tool && buttonsDown())
                return GLib.SOURCE_CONTINUE;
            this._buttonsUpWait = 0;
            if (this._tool)
                this._setReactive(true);
            return GLib.SOURCE_REMOVE;
        });
    }

    _setReactive(reactive) {
        if (this._layer.reactive === reactive)
            return;
        this._layer.reactive = reactive;
        // GNOME 49 and later set cursors per actor; earlier versions set one for the display.
        if (this._layer.set_cursor_type)
            this._layer.set_cursor_type(reactive ? Clutter.CursorType.CROSSHAIR : Clutter.CursorType.INHERIT);
        else
            global.display.set_cursor(reactive ? Meta.Cursor.CROSSHAIR : Meta.Cursor.DEFAULT);
        // A grab makes the very next press the overlay's, even when the mouse has not moved since
        // the chord was pressed and Mutter still routes the pointer to the app below.
        // The app keeps its keyboard focus, so an open menu or a focused field survives drawing.
        if (reactive) {
            this._grab = global.stage.grab(this._layer);
        } else {
            this._grab?.dismiss();
            this._grab = null;
        }
    }

    _onPress(event) {
        const button = event.get_button();
        if (button === SECONDARY_BUTTON) {
            this._clear();
            return Clutter.EVENT_STOP;
        }
        if (button !== PRIMARY_BUTTON || !this._tool)
            return Clutter.EVENT_STOP;
        const point = event.get_coords();
        if (this._tool === 'eraser') {
            this._drag = {stroke: null, erasingFrom: point, grows: true};
            this._erase(point, point);
        } else {
            this._drag = {stroke: new Stroke(this._tool, point, this._style), erasingFrom: null, grows: true};
            this._layer.add_child(this._drag.stroke.actor);
        }
        return Clutter.EVENT_STOP;
    }

    _onMotion(event) {
        const point = event.get_coords();
        if (this._drag?.stroke) {
            this._drag.stroke.extend(point);
        } else if (this._drag?.erasingFrom) {
            this._erase(this._drag.erasingFrom, point);
            this._drag.erasingFrom = point;
        }
        return Clutter.EVENT_STOP;
    }

    _onRelease(event) {
        if (event.get_button() !== PRIMARY_BUTTON)
            return Clutter.EVENT_STOP;
        this._drag?.stroke?.extend(event.get_coords());
        const drawing = this._finishDrag();
        if (drawing)
            this._onFinished(drawing);
        if (!this._tool)
            this._setReactive(false);
        return Clutter.EVENT_STOP;
    }

    // Ends a drag and returns the drawing it made; an erase just stops, and returns null.
    _finishDrag() {
        const stroke = this._drag?.stroke;
        this._drag = null;
        if (!stroke)
            return null;
        if (stroke.isEmpty()) {
            stroke.actor.destroy();
            return null;
        }
        this._strokes.push(stroke);
        const afterRemoval = this._inkRemoved;
        this._inkRemoved = false;
        return {
            shape: stroke.shape,
            started_us: stroke.startedUs,
            finished_us: GLib.get_monotonic_time(),
            bounds: stroke.bounds(),
            samples: stroke.samples(),
            after_removal: afterRemoval,
        };
    }

    _erase(from, to) {
        this._strokes = this._strokes.filter(stroke => {
            if (!stroke.touchedBy(from, to))
                return true;
            stroke.actor.destroy();
            this._inkRemoved = true;
            return false;
        });
    }

    // Removes every drawing, one in progress too, whose drag then only keeps the pointer.
    _clear() {
        if (this._drag?.stroke) {
            this._drag.stroke.actor.destroy();
            this._drag.stroke = null;
        }
        for (const stroke of this._strokes)
            stroke.actor.destroy();
        this._strokes = [];
        this._inkRemoved = true;
    }
}

function buttonsDown() {
    const [, , mods] = global.get_pointer();
    return (mods & BUTTONS_MASK) !== 0;
}
