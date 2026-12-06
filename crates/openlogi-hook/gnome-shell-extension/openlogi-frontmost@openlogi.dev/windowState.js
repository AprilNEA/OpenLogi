// Window placement memory for GNOME Wayland.
//
// GNOME does not let ordinary clients position a toplevel, and it does not
// implement wlr-layer-shell, so the app cannot restore the main window itself.
// The shell adapter delegates all lifecycle transitions and policy decisions to
// `WindowStateTracker` in `windowStatePolicy.js`.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import {TRANSIENT_APP_IDS, WindowStateTracker} from './windowStatePolicy.js';

export {TRANSIENT_APP_IDS};

function configDir() {
    return GLib.build_filenamev([GLib.get_user_config_dir(), 'openlogi']);
}

function statePath() {
    return GLib.build_filenamev([configDir(), 'gnome-window-state.json']);
}

function readText(path) {
    try {
        const [ok, contents] = Gio.File.new_for_path(path).load_contents(null);
        return ok ? new TextDecoder().decode(contents) : null;
    } catch {
        return null;
    }
}

function writeText(path, text) {
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
        Gio.File.new_for_path(path).replace_contents(
            new TextEncoder().encode(text),
            null,
            false,
            Gio.FileCreateFlags.NONE,
            null);
        return true;
    } catch (error) {
        console.log(`OpenLogi window state: could not write ${path}: ${error}`);
        return false;
    }
}

export class WindowStateManager {
    constructor() {
        this._tracker = new WindowStateTracker({
            readState: () => readText(statePath()),
            writeState: text => writeText(statePath(), text),
            scheduleTimeout: (delayMs, callback) => GLib.timeout_add(
                GLib.PRIORITY_DEFAULT,
                delayMs,
                () => (callback() ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE)),
            cancelTimeout: id => GLib.source_remove(id),
            log: message => console.log(message),
        });
    }

    enable() {
        this._tracker.enable(global.display);
    }

    disable() {
        this._tracker.disable();
    }
}
