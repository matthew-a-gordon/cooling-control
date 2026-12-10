// Run with: gjs -m frontends/gnome-shell/test/status.test.js
import {interpret, panelText, formatChannel, tempLevel, formatTemp} from '../cooling-control@local/status.js';

let failures = 0;
function eq(actual, expected, what) {
    if (actual !== expected) {
        failures++;
        print(`FAIL ${what}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

const now = 1000;
const status = {
    version: 1, updated: 998, stale_after: 30,
    temperatures: [
        {id: 'cpu', label: 'CPU', celsius: 43.14, limit: 95},
        {id: 'gpu', label: 'GPU', celsius: null, limit: 90},
        {id: 'coolant', label: 'Coolant', celsius: 46.0, limit: 50},
    ],
    channels: [
        {id: 'pump', label: 'Pump', device: 'D5 Next', duty: 10, rpm: 2341},
        {id: 'fan1', label: 'Radiator fan 1', device: 'Quadro', duty: null, rpm: null},
    ],
    faults: [],
};
const text = s => JSON.stringify(s);

eq(interpret(null, now).state, 'offline', 'missing file');
eq(interpret('{', now).state, 'error', 'bad json');
eq(interpret(text({...status, version: 2}), now).state, 'error', 'future version');
eq(interpret(text({...status, updated: 900}), now).state, 'stale', 'old snapshot');
eq(interpret(text(status), now).state, 'ok', 'healthy');
eq(interpret(text({...status, faults: [{summary: 's', detail: 'd'}]}), now).state, 'fault', 'faults');

eq(panelText(interpret(text(status), now)), 'CPU 43°  GPU N/A  H₂O 46.0°  Pump 2341', 'panel text');
eq(panelText(interpret(null, now)), 'Cooling offline', 'panel offline');

eq(formatChannel(status.channels[0]), '2341 RPM at 10%', 'channel');
eq(formatChannel(status.channels[1]), 'N/A, not controlled', 'channel down');
eq(tempLevel(status.temperatures[0]), 'normal', 'cpu level');
eq(tempLevel(status.temperatures[1]), 'missing', 'gpu level');
eq(tempLevel(status.temperatures[2]), 'warning', 'coolant at 92% of limit');
eq(formatTemp(43.14), '43.1°C', 'temp');

print(failures === 0 ? 'all status.js tests passed' : `${failures} failure(s)`);
if (failures > 0)
    imports.system.exit(1);
