// OpenLogi Frontmost Window — GNOME Shell extension.
//
// Exports a tiny D-Bus service that returns the WM_CLASS of the currently
// focused window and signals focus changes. OpenLogi's `gnome_shell` backend
// uses this to drive per-app mouse-profile switching on GNOME Wayland, where
// the focused window is otherwise not visible to ordinary clients.
//
// It also keeps Actions Ring surfaces out of GNOME's window animations so
// their initial pointer coordinates stay valid, hand keyboard focus from a
// ring back to the window it opened over so the shortcut a slot injects
// reaches that window, and remember where the user left the main window (GNOME
// does not let a Wayland client place its own toplevel). No window contents or
// input are read. ESM module style; targets GNOME Shell 45+.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {Extension, InjectionManager} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

import {withoutRingAnimation} from './ringAnimation.js';
import {ringFocusGuard} from './ringFocus.js';
import {WindowStateManager} from './windowState.js';
import {attachAttentionFilter, detachAttentionFilter} from './windowStatePolicy.js';

const DBUS_NAME = 'org.openlogi.Frontmost';
const DBUS_PATH = '/org/openlogi/Frontmost';
const DBUS_INTERFACE = `
<node>
  <interface name="org.openlogi.Frontmost">
    <method name="GetFocusedWmClass">
      <arg type="s" direction="out" name="wmClass"/>
    </method>
    <signal name="FocusedWmClassChanged">
      <arg type="s" name="wmClass"/>
    </signal>
  </interface>
</node>`;

export default class OpenLogiFrontmostExtension extends Extension {
    enable() {
        this._dbus = Gio.DBusExportedObject.wrapJSObject(DBUS_INTERFACE, this);
        this._dbus.export(Gio.DBus.session, DBUS_PATH);
        this._nameId = Gio.bus_own_name_on_connection(
            Gio.DBus.session,
            DBUS_NAME,
            Gio.BusNameOwnerFlags.NONE,
            null,
            null);
        const guardRingFocus = ringFocusGuard(
            global.display.focus_window, () => global.get_current_time());
        this._focusChangedId = global.display.connect(
            'notify::focus-window',
            () => {
                // Handing focus back re-enters this handler for the app,
                // which emits; the ring itself is never published.
                if (!guardRingFocus(global.display.focus_window))
                    this._emitFocusedWmClassChanged();
            });

        this._ringAnimations = new InjectionManager();
        this._ringAnimations.overrideMethod(
            Main.wm, '_shouldAnimateActor', withoutRingAnimation);

        // GNOME's `Main.windowAttentionHandler` announces every demanding
        // background window as "X is ready". OpenLogi's transient OSD/notice/
        // ring surfaces are created in the background and are not user-facing
        // windows; keep them out of that notification (and the task list).
        this._attentionHandler = Main.windowAttentionHandler ?? null;
        this._attentionToken = {};
        if (!attachAttentionFilter(global.display, this._attentionHandler, this._attentionToken)) {
            this._attentionHandler = null;
            this._attentionToken = null;
        }

        this._windowState = new WindowStateManager();
        this._windowState.enable();
    }

    disable() {
        this._windowState?.disable();
        this._windowState = null;
        if (this._attentionHandler && this._attentionToken)
            detachAttentionFilter(global.display, this._attentionHandler, this._attentionToken);
        this._attentionHandler = null;
        this._attentionToken = null;
        this._ringAnimations?.clear();
        this._ringAnimations = null;
        if (this._focusChangedId) {
            global.display.disconnect(this._focusChangedId);
            this._focusChangedId = 0;
        }
        if (this._nameId) {
            Gio.bus_unown_name(this._nameId);
            this._nameId = 0;
        }
        if (this._dbus) {
            this._dbus.unexport();
            this._dbus = null;
        }
    }

    // D-Bus method org.openlogi.Frontmost.GetFocusedWmClass.
    GetFocusedWmClass() {
        const win = global.display.focus_window;
        if (!win)
            return '';
        return win.get_wm_class() || '';
    }

    _emitFocusedWmClassChanged() {
        if (this._dbus) {
            this._dbus.emit_signal(
                'FocusedWmClassChanged',
                new GLib.Variant('(s)', [this.GetFocusedWmClass()]));
        }
    }
}
