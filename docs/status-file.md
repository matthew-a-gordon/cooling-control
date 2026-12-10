# Status file

The daemon writes a JSON snapshot to `/run/cooling-control/status.json` at the
end of every control cycle (every 2 seconds by default).  It is the only
interface between the daemon and desktop widgets: a widget reads the file and
never talks to the daemon or the hardware.  To support a new desktop, write a
new reader; the daemon does not change.

Readers in this repo:

| Desktop | Location |
|---|---|
| GNOME Shell | `frontends/gnome-shell/` |

## Lifecycle

- systemd creates `/run/cooling-control/` when the service starts and deletes
  it when the service stops.  **A missing file means the daemon is not
  running.**
- The file is replaced atomically (written to `status.json.tmp`, then
  renamed), so a reader never sees a partial write.  Re-open the file on every
  read rather than keeping a handle open, since a rename replaces the inode.
- The file is world-readable.
- Set `COOLING_CONTROL_STATUS=/some/path.json` to move it.  The daemon and the
  GNOME extension both honour this, which is useful for testing.

## Format (version 1)

```json
{
  "version": 1,
  "updated": 1796915665,
  "stale_after": 30,
  "temperatures": [
    {"id": "cpu",         "label": "CPU",         "celsius": 43.1, "limit": 95.0},
    {"id": "gpu",         "label": "GPU",         "celsius": 34.0, "limit": 90.0},
    {"id": "coolant",     "label": "Coolant",     "celsius": 30.8, "limit": 50.0},
    {"id": "motherboard", "label": "Motherboard", "celsius": 55.6, "limit": 80.0}
  ],
  "channels": [
    {"id": "pump", "label": "Pump",            "device": "D5 Next", "duty": 10, "rpm": 2409},
    {"id": "fan1", "label": "Radiator fan 1",  "device": "Quadro",  "duty": 20, "rpm": 713},
    {"id": "fan2", "label": "Radiator fan 2",  "device": "Quadro",  "duty": 20, "rpm": 658},
    {"id": "fan3", "label": "Motherboard fan", "device": "Quadro",  "duty": 50, "rpm": 784}
  ],
  "faults": [
    {"summary": "Cooling fault: Quadro speed check failed",
     "detail": "fan3 at 0 RPM while set to 50% (expected at least 100 RPM)"}
  ]
}
```

| Field | Meaning |
|---|---|
| `version` | Format version.  Incompatible changes bump it; readers should refuse versions they don't know.  New fields may be added without a bump. |
| `updated` | Unix time in seconds when the snapshot was written. |
| `stale_after` | If `now - updated` exceeds this many seconds, treat the data as stale: the daemon is hung or stuck on a device. |
| `temperatures[].celsius` | Smoothed reading, one decimal.  `null` if the sensor is unavailable. |
| `temperatures[].limit` | Emergency-shutdown limit.  The daemon warns from 90% of it. |
| `channels[].duty` | Duty (0–100%) commanded this cycle.  `null` if the device could not be driven. |
| `channels[].rpm` | Measured speed.  `null` if it cannot be read. |
| `faults` | Faults the daemon has notified and that have not cleared, the same ones sent as desktop notifications.  Empty when healthy. |

Use `id` to pick specific entries and `label` for display.  The order of the
arrays is stable but readers should not depend on it.

## Writing a reader

A reader needs to tell apart five states:

1. **Offline:** the file does not exist.
2. **Error:** the file exists but is not valid JSON or has an unknown `version`.
3. **Stale:** `now - updated > stale_after`.
4. **Fault:** `faults` is non-empty.
5. **OK:** none of the above.

Show offline, stale and fault states prominently: each means cooling may not
be under control.

As an example, a Waybar `custom` module (as used by Omarchy) can be a script
that prints one JSON line per poll:

```bash
#!/bin/bash
f=/run/cooling-control/status.json
[ -f "$f" ] || { echo '{"text":"Cooling offline","class":"critical"}'; exit; }
jq -c --argjson now "$(date +%s)" '
  def t(id): (.temperatures[] | select(.id == id) | .celsius // "N/A");
  def rpm(id): (.channels[] | select(.id == id) | .rpm // "N/A");
  {text: "CPU \(t("cpu"))° H₂O \(t("coolant"))° Pump \(rpm("pump"))",
   tooltip: ([.faults[].summary] | join("\n")),
   class: (if $now - .updated > .stale_after then "critical"
           elif (.faults | length) > 0 then "critical" else "normal" end)}' "$f"
```
