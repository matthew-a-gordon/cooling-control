// Reading and formatting of the cooling-control status file.
//
// No GNOME imports here, so this runs under plain `gjs -m` for tests.  The
// file format is documented in docs/status-file.md.

export const DEFAULT_STATUS_PATH = '/run/cooling-control/status.json';
export const SUPPORTED_VERSION = 1;

// Shown in the top bar, in order.  `temperature` and `channel` are ids from
// the status file; edit this list to change what the panel shows.
export const PANEL_ITEMS = [
    {temperature: 'cpu', short: 'CPU', decimals: 0},
    {temperature: 'gpu', short: 'GPU', decimals: 0},
    {temperature: 'coolant', short: 'H₂O', decimals: 1},
    {channel: 'pump', short: 'Pump'},
];

const WARNING_FRACTION = 0.9; // same threshold the daemon warns at

/**
 * Classify the status file contents.
 *
 * @param {string|null} text file contents, or null if the file is missing
 * @param {number} nowSecs current Unix time in seconds
 * @returns {{state: string, status?: object, message?: string}} where state
 *   is 'ok', 'fault' (daemon reports faults), 'stale' (no recent update),
 *   'offline' (no file: daemon stopped) or 'error' (file unusable)
 */
export function interpret(text, nowSecs) {
    if (text === null)
        return {state: 'offline', message: 'cooling-control is not running'};

    let status;
    try {
        status = JSON.parse(text);
    } catch (e) {
        return {state: 'error', message: `Status file unreadable: ${e.message}`};
    }
    if (status.version !== SUPPORTED_VERSION) {
        return {
            state: 'error',
            message: `Status file version ${status.version} not supported (expected ${SUPPORTED_VERSION})`,
        };
    }

    const age = Math.max(0, Math.round(nowSecs - status.updated));
    if (age > status.stale_after)
        return {state: 'stale', status, message: `No update from cooling-control for ${age} s`};

    return {state: status.faults.length > 0 ? 'fault' : 'ok', status};
}

export function formatTemp(celsius, decimals = 1) {
    return celsius === null ? 'N/A' : `${celsius.toFixed(decimals)}°C`;
}

/** 'normal', 'warning' (at or above 90% of the limit) or 'missing'. */
export function tempLevel(t) {
    if (t.celsius === null)
        return 'missing';
    return t.celsius >= t.limit * WARNING_FRACTION ? 'warning' : 'normal';
}

export function formatChannel(ch) {
    const rpm = ch.rpm === null ? 'N/A' : `${ch.rpm} RPM`;
    return ch.duty === null ? `${rpm}, not controlled` : `${rpm} at ${ch.duty}%`;
}

/** 'normal' or 'missing' (speed unreadable or channel not controlled). */
export function channelLevel(ch) {
    return ch.rpm === null || ch.duty === null ? 'missing' : 'normal';
}

/** Text for the top bar. */
export function panelText(view, items = PANEL_ITEMS) {
    switch (view.state) {
    case 'offline':
        return 'Cooling offline';
    case 'error':
        return 'Cooling error';
    case 'stale':
        return 'Cooling stale';
    }

    const {temperatures, channels} = view.status;
    const parts = [];
    for (const item of items) {
        if (item.temperature) {
            const t = temperatures.find(x => x.id === item.temperature);
            if (!t)
                continue;
            const value = t.celsius === null ? 'N/A' : `${t.celsius.toFixed(item.decimals ?? 0)}°`;
            parts.push(`${item.short} ${value}`);
        } else if (item.channel) {
            const ch = channels.find(x => x.id === item.channel);
            if (!ch)
                continue;
            parts.push(`${item.short} ${ch.rpm === null ? 'N/A' : ch.rpm}`);
        }
    }
    return parts.join('  ');
}
