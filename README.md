# cooling-control

> [!WARNING]
> This controls your PC's cooling. Take personal accountability for understanding what the software does and whether you're comfortable trusting your PC to it. I think it has reasonable safety features, but use at your own risk.

A single-binary Rust daemon that monitors CPU, GPU, coolant, and NIC temperatures
and controls an Aquacomputer Quadro fan controller and D5 Next pump/reservoir.

## How it works

| Layer | Role |
|---|---|
| **sysfs / k10temp** | Read CPU Tccd die temperatures |
| **sysfs / d5next** | Read coolant temperature (kernel hwmon driver) |
| **sysfs / NIC hwmon** | Read PHY + MAC temperatures |
| **NVML** | Read NVIDIA GPU temperature |
| **hidraw (HID feature reports)** | Write fan/pump speed commands to devices |

All sensor reads go through the kernel's hwmon interface — no libusb, no
exclusive device claims.  The daemon coexists peacefully with the
`aquacomputer_d5next` kernel driver.

## Hardware

- Aquacomputer Quadro — controls fan1 + fan2 (radiator), fan3 (NIC cooling)
- Aquacomputer D5 Next — controls pump speed, provides coolant temperature
- NVIDIA GPU — temperature read via NVML (optional; skipped gracefully if absent)

## Installation

```bash
# Build dependencies (Fedora/RHEL)
sudo dnf install systemd-devel

# Build and install
sudo ./install.sh
```

The script builds the Rust binary, copies it to `/opt/cooling-control/`,
installs the systemd unit, and creates a default config if one doesn't exist.

## Configuration

`/etc/cooling-control/config.json` — edited live, read at startup.

```jsonc
{
    "monitoring": {
        "interval": 2.0,         // seconds between control cycles
        "smoothing_factor": 0.2  // EMA alpha; CPU/GPU get ×0.5 for extra damping
    },
    "fan_curve": {
        // [temp_°C, duty_%, temp_°C, duty_%, …] — linearly interpolated
        "radiator_profile":    [20, 10, 30, 25, 35, 50, 40, 80, 45, 100],
        "motherboard_profile": [50, 25, 60, 50, 70, 100]
    },
    "pump_curve": {
        "profile": [30, 5, 40, 10, 50, 25, 60, 65, 70, 100]
    },
    "temperature_limits": {
        // At 90% of a limit: log + desktop notification (urgency=critical)
        // At 100% of a limit: ramp all fans/pump to 100%, notify, then poweroff
        "cpu_max": 95.0,
        "gpu_max": 90.0,
        "coolant_max": 50.0,
        "motherboard_max": 80.0
    }
}
```

### Control routing

| Fan/pump | Controlled by | Device |
|---|---|---|
| fan1 + fan2 | coolant temp | Quadro |
| fan3 | NIC (PHY/MAC) temp | Quadro |
| fan4 | not in config → 100% | Quadro |
| pump | max(CPU, GPU) temp | D5 Next |
| D5 fan | not in config → 100% | D5 Next |

If a temperature source is unavailable, its channel(s) fall back to 100% duty
(more cooling, never less).

## Alerts

Every fault is logged to the journal and sent as a desktop notification to
each logged-in user (via `notify-send`, run as that user):

| Condition | Notified after |
|---|---|
| Quadro or D5 Next missing, or a pwm write fails | 2 consecutive cycles |
| Pump below 500 RPM, or a fan below 100 RPM while set to 20% or more | 3 cycles |
| A temperature sensor stops reading | 2 cycles |
| A temperature reaches 90% of its limit | 1 cycle |
| Invalid config file (running on defaults) | 1 cycle |
| The daemon panics | immediately |

Faults are critical-urgency notifications.  An ongoing fault is re-sent every
10 minutes, so one that starts before you log in still reaches you.  When it
clears, a "recovered" notice follows.  A temperature warning clears once the
reading drops below 85% of its limit.

The daemon looks up both devices' hwmon directories every cycle, so it keeps
working after a USB reset moves them to a new `hwmonN`.  When it stops, it
sets every fan and the pump to 100%.

To check that notifications reach your session:

```bash
/opt/cooling-control/cooling-control --test-notify
```

Restarting the service while you are logged in also sends a
"Cooling control started" notification, which confirms delivery from inside
the systemd sandbox.

## Desktop widget

Each cycle the daemon writes a JSON snapshot of temperatures, pump and fan
speeds, and active faults to `/run/cooling-control/status.json`.  Desktop
widgets read only that file, so supporting another desktop means writing
another reader.  The format and a Waybar example are in
[docs/status-file.md](docs/status-file.md).

### GNOME Shell

`frontends/gnome-shell/` contains a top bar indicator that shows CPU, GPU and
coolant temperatures and pump RPM.  It turns red with a warning icon on any
fault, or when the daemon is stopped or stale.  Its menu lists every sensor,
pump and fan speed, and the active faults.

```bash
# As your normal user, not root
./frontends/gnome-shell/install.sh
```

Log out and back in to load it (GNOME on Wayland only picks up new or changed
extensions at login).  To change what the top bar shows, edit `PANEL_ITEMS` in
`status.js` and reinstall.

Run the formatting tests with `gjs -m frontends/gnome-shell/test/status.test.js`.

## Service management

```bash
# View live logs
journalctl -u cooling-control -f

# Status
systemctl status cooling-control

# Restart after config change
systemctl restart cooling-control
```

### Debug / verbose logging

```bash
sudo RUST_LOG=debug /opt/cooling-control/cooling-control
```

## Manual test run

```bash
sudo ./target/release/cooling-control
```

Verify fan speeds respond by reading sysfs before and after startup:

```bash
# Quadro: fan1-4 PWM values (0–255)
cat /sys/class/hwmon/hwmon5/pwm{1,2,3,4}

# D5 Next: pump PWM value
cat /sys/class/hwmon/hwmon4/pwm1
```

## Uninstall

```bash
sudo systemctl stop cooling-control
sudo systemctl disable cooling-control
sudo rm /etc/systemd/system/cooling-control.service
sudo rm -rf /opt/cooling-control
sudo systemctl daemon-reload
```

Config (`/etc/cooling-control/`) and any logs are left in place.
