// Top bar indicator for the cooling-control daemon.
//
// Reads the daemon's status file every 2 seconds.  Set COOLING_CONTROL_STATUS
// in the session environment to read a different file (for testing).

import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {
    DEFAULT_STATUS_PATH,
    channelLevel,
    formatChannel,
    formatTemp,
    interpret,
    panelText,
    tempLevel,
} from './status.js';

const POLL_SECONDS = 2;
const LEVEL_CLASSES = ['warning', 'missing'].map(l => `cooling-control-${l}`);

/** A non-interactive menu row: name on the left, value on the right. */
class ValueRow extends PopupMenu.PopupBaseMenuItem {
    static {
        GObject.registerClass(this);
    }

    constructor() {
        super({reactive: false, can_focus: false});
        this._name = new St.Label({x_expand: true, y_align: Clutter.ActorAlign.CENTER});
        this._value = new St.Label({
            style_class: 'cooling-control-value',
            y_align: Clutter.ActorAlign.CENTER,
        });
        this.add_child(this._name);
        this.add_child(this._value);
    }

    update(name, value, level) {
        this._name.text = name;
        this._value.text = value;
        for (const cls of LEVEL_CLASSES)
            this._value.remove_style_class_name(cls);
        if (level !== 'normal')
            this._value.add_style_class_name(`cooling-control-${level}`);
    }
}

/** A non-interactive menu row showing one fault: summary over wrapped detail. */
class FaultRow extends PopupMenu.PopupBaseMenuItem {
    static {
        GObject.registerClass(this);
    }

    constructor(fault) {
        super({reactive: false, can_focus: false});
        const box = new St.BoxLayout({orientation: Clutter.Orientation.VERTICAL, x_expand: true});
        box.add_child(new St.Label({text: fault.summary, style_class: 'cooling-control-fault-summary'}));
        const detail = new St.Label({text: fault.detail, style_class: 'cooling-control-fault-detail'});
        detail.clutter_text.line_wrap = true;
        box.add_child(detail);
        this.add_child(box);
    }
}

class CoolingIndicator extends PanelMenu.Button {
    static {
        GObject.registerClass(this);
    }

    constructor() {
        super(0.5, 'Cooling Control');

        const box = new St.BoxLayout({style_class: 'panel-status-menu-box'});
        this._icon = new St.Icon({
            icon_name: 'dialog-warning-symbolic',
            style_class: 'system-status-icon',
            visible: false,
        });
        this._label = new St.Label({
            text: 'Cooling…',
            style_class: 'cooling-control-panel-label',
            y_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });
        box.add_child(this._icon);
        box.add_child(this._label);
        this.add_child(box);

        this._message = new PopupMenu.PopupMenuItem('', {reactive: false, can_focus: false});
        this._message.label.add_style_class_name('cooling-control-alert');
        this.menu.addMenuItem(this._message);

        this._tempHeader = new PopupMenu.PopupSeparatorMenuItem('Temperatures');
        this._temps = new PopupMenu.PopupMenuSection();
        this._channelHeader = new PopupMenu.PopupSeparatorMenuItem('Pump and fans');
        this._channels = new PopupMenu.PopupMenuSection();
        this._faultHeader = new PopupMenu.PopupSeparatorMenuItem('Faults');
        this._faults = new PopupMenu.PopupMenuSection();
        for (const item of [this._tempHeader, this._temps, this._channelHeader,
            this._channels, this._faultHeader, this._faults])
            this.menu.addMenuItem(item);

        this._tempRows = new Map();
        this._channelRows = new Map();
        this._faultsShown = null;

        const path = GLib.getenv('COOLING_CONTROL_STATUS') ?? DEFAULT_STATUS_PATH;
        this._file = Gio.File.new_for_path(path);
        this._cancellable = new Gio.Cancellable();

        this._refresh();
        this._timeoutId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, POLL_SECONDS, () => {
            this._refresh();
            return GLib.SOURCE_CONTINUE;
        });
    }

    _refresh() {
        this._file.load_contents_async(this._cancellable, (file, result) => {
            let text = null;
            try {
                const [, bytes] = file.load_contents_finish(result);
                text = new TextDecoder().decode(bytes);
            } catch (e) {
                if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                    return;
                if (!e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) {
                    this._show({state: 'error', message: `Cannot read ${file.get_path()}: ${e.message}`});
                    return;
                }
            }
            this._show(interpret(text, Date.now() / 1000));
        });
    }

    _show(view) {
        const healthy = view.state === 'ok';
        this._label.text = panelText(view);
        this._icon.visible = !healthy;
        if (healthy)
            this._label.remove_style_class_name('cooling-control-alert');
        else
            this._label.add_style_class_name('cooling-control-alert');

        this._message.visible = Boolean(view.message);
        this._message.label.text = view.message ?? '';

        const status = view.status;
        for (const item of [this._tempHeader, this._temps, this._channelHeader, this._channels])
            item.visible = Boolean(status);
        if (!status) {
            this._showFaults([]);
            return;
        }

        this._syncRows(this._temps, this._tempRows, status.temperatures,
            (row, t) => row.update(t.label, formatTemp(t.celsius), tempLevel(t)));
        this._syncRows(this._channels, this._channelRows, status.channels,
            (row, ch) => row.update(ch.label, formatChannel(ch), channelLevel(ch)));
        this._showFaults(status.faults);
    }

    /** Update rows in place so an open menu does not flicker every poll. */
    _syncRows(section, rows, entries, update) {
        const ids = entries.map(e => e.id);
        if (ids.join('\n') !== [...rows.keys()].join('\n')) {
            section.removeAll();
            rows.clear();
            for (const id of ids) {
                const row = new ValueRow();
                rows.set(id, row);
                section.addMenuItem(row);
            }
        }
        for (const entry of entries)
            update(rows.get(entry.id), entry);
    }

    _showFaults(faults) {
        const key = JSON.stringify(faults);
        if (key === this._faultsShown)
            return;
        this._faultsShown = key;
        this._faults.removeAll();
        for (const fault of faults)
            this._faults.addMenuItem(new FaultRow(fault));
        this._faultHeader.visible = faults.length > 0;
    }

    _onDestroy() {
        this._cancellable.cancel();
        if (this._timeoutId) {
            GLib.source_remove(this._timeoutId);
            this._timeoutId = 0;
        }
        super._onDestroy();
    }
}

export default class CoolingControlExtension extends Extension {
    enable() {
        this._indicator = new CoolingIndicator();
        Main.panel.addToStatusArea(this.uuid, this._indicator);
    }

    disable() {
        this._indicator?.destroy();
        this._indicator = null;
    }
}
