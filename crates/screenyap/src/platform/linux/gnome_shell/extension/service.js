// The D-Bus interface screenyap drives the overlay through.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';

import {Indicator} from './indicator.js';
import {Overlay} from './overlay.js';

// Bumped whenever the D-Bus interface changes, so screenyap never drives an older extension.
const PROTOCOL_VERSION = 6;

const BUS_NAME = 'io.github.romnn.Screenyap.Overlay';
const OBJECT_PATH = '/io/github/romnn/Screenyap/Overlay';
const INTERFACE = `
<node>
  <interface name="io.github.romnn.Screenyap.Overlay1">
    <property name="ProtocolVersion" type="u" access="read"/>
    <method name="Begin">
      <arg name="style" type="s" direction="in"/>
      <arg name="area" type="s" direction="in"/>
      <arg name="pill" type="b" direction="out"/>
    </method>
    <method name="HidePill"/>
    <method name="SetHidden">
      <arg name="hidden" type="b" direction="in"/>
    </method>
    <method name="ShowIndicator">
      <arg name="take" type="t" direction="in"/>
    </method>
    <method name="HideIndicator"/>
    <method name="End"/>
    <method name="SetTool">
      <arg name="tool" type="s" direction="in"/>
    </method>
    <method name="GrowTool">
      <arg name="tool" type="s" direction="in"/>
    </method>
    <method name="FinishDrawing">
      <arg name="drawing" type="s" direction="out"/>
    </method>
    <method name="FocusedWindow">
      <arg name="window" type="s" direction="out"/>
    </method>
    <method name="Desktop">
      <arg name="desktop" type="s" direction="out"/>
    </method>
    <method name="CopyToClipboard">
      <arg name="text" type="s" direction="in"/>
    </method>
    <signal name="DrawingFinished">
      <arg name="drawing" type="s"/>
    </signal>
    <signal name="StopRequested">
      <arg name="take" type="t"/>
    </signal>
  </interface>
</node>`;

export class Service {
    constructor() {
        this._overlay = null;
        this._indicator = null;
        this._ownerWatch = 0;
        this._dbus = Gio.DBusExportedObject.wrapJSObject(INTERFACE, this);
        this._dbus.export(Gio.DBus.session, OBJECT_PATH);
        this._nameId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME, Gio.BusNameOwnerFlags.NONE, null, null);
    }

    get ProtocolVersion() {
        return PROTOCOL_VERSION;
    }

    BeginAsync([styleJson, areaJson], invocation) {
        try {
            const style = JSON.parse(styleJson);
            const area = JSON.parse(areaJson);
            // Checked before anything changes, so a bad request leaves no layer behind.
            if (![area?.x, area?.y, area?.width, area?.height].every(Number.isFinite))
                throw new Error(`the recorded area ${areaJson} is not a rectangle`);
            this._end();
            this._overlay = new Overlay(style, area, drawing => {
                this._dbus.emit_signal('DrawingFinished', new GLib.Variant('(s)', [JSON.stringify(drawing)]));
            });
            // If screenyap goes away mid-recording, end the overlay so it can never keep the
            // mouse from the apps.
            this._ownerWatch = Gio.bus_watch_name_on_connection(
                Gio.DBus.session, invocation.get_sender(), Gio.BusNameWatcherFlags.NONE,
                null, () => this._end());
            invocation.return_value(new GLib.Variant('(b)', [this._overlay.showsPill]));
        } catch (error) {
            invocation.return_dbus_error('io.github.romnn.Screenyap.Error', String(error));
        }
    }

    HidePill() {
        this._overlay?.hidePill();
    }

    SetHidden(hidden) {
        this._overlay?.setHidden(hidden);
    }

    // Shows the recording icon in the top bar for the recording `take`, whose number a click
    // sends back so it can never stop a later recording.
    ShowIndicator(take) {
        this.HideIndicator();
        // Only alongside an overlay, whose owner watch removes the icon if screenyap goes away.
        if (!this._overlay)
            return;
        this._indicator = new Indicator(() => {
            this._dbus.emit_signal('StopRequested', new GLib.Variant('(t)', [take]));
        });
    }

    HideIndicator() {
        this._indicator?.destroy();
        this._indicator = null;
    }

    End() {
        this._end();
    }

    SetTool(tool) {
        this._overlay?.setTool(tool || null);
    }

    GrowTool(tool) {
        this._overlay?.growTool(tool);
    }

    // Puts the tool away, and returns the drawing that finished as `DrawingFinished` tells it, or
    // an empty string.
    FinishDrawing() {
        const drawing = this._overlay?.finishDrawing();
        return drawing ? JSON.stringify(drawing) : '';
    }

    FocusedWindow() {
        const window = global.display.focus_window;
        if (!window)
            return '';
        const {x, y, width, height} = window.get_frame_rect();
        return JSON.stringify({frame: {x, y, width, height}, title: window.get_title() ?? null});
    }

    // The monitors, and where the pointer is among them.
    Desktop() {
        const [x, y] = global.get_pointer();
        const monitors = Main.layoutManager.monitors.map(monitor => ({
            x: monitor.x, y: monitor.y, width: monitor.width, height: monitor.height,
        }));
        return JSON.stringify({monitors, pointer: {x, y}});
    }

    CopyToClipboard(text) {
        St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
    }

    destroy() {
        this._end();
        Gio.bus_unown_name(this._nameId);
        this._dbus.unexport();
    }

    _end() {
        if (this._ownerWatch) {
            Gio.bus_unwatch_name(this._ownerWatch);
            this._ownerWatch = 0;
        }
        this._overlay?.destroy();
        this._overlay = null;
        this.HideIndicator();
    }
}
