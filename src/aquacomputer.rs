use anyhow::{anyhow, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tracing::debug;

// ---------------------------------------------------------------------------
// Device descriptors
// ---------------------------------------------------------------------------

pub struct Channel {
    pub name: &'static str,
    /// Display name for status readers, or `None` if nothing is plugged into
    /// this header.  Unlabelled channels run at the fallback duty and are not
    /// speed-checked or reported.
    pub label: Option<&'static str>,
    /// hwmon pwm attribute that sets this channel's duty.
    pub pwm: &'static str,
    /// hwmon attribute that reports this channel's speed in RPM.
    pub rpm_input: &'static str,
    /// Below this RPM the channel counts as stalled...
    pub min_rpm: u32,
    /// ...but only when commanded at or above this duty (%).  Fans may stop
    /// at low duty; the D5 pump always spins.
    pub check_from_duty: u8,
}

pub struct DeviceDescriptor {
    /// Human-readable device name for logs and notifications.
    pub label: &'static str,
    /// Value of the hwmon `name` file exposed by the kernel `aquacomputer_d5next` driver.
    pub hwmon_name: &'static str,
    /// What stops working while this device is unreachable.
    pub impact: &'static str,
    pub channels: &'static [Channel],
}

const fn fan(
    name: &'static str,
    label: Option<&'static str>,
    pwm: &'static str,
    rpm_input: &'static str,
) -> Channel {
    Channel { name, label, pwm, rpm_input, min_rpm: 100, check_from_duty: 20 }
}

pub static QUADRO: DeviceDescriptor = DeviceDescriptor {
    label: "Quadro",
    hwmon_name: "quadro",
    impact: "radiator and motherboard fan speeds are not being controlled",
    channels: &[
        fan("fan1", Some("Radiator fan 1"), "pwm1", "fan1_input"),
        fan("fan2", Some("Radiator fan 2"), "pwm2", "fan2_input"),
        fan("fan3", Some("Motherboard fan"), "pwm3", "fan3_input"),
        fan("fan4", None, "pwm4", "fan4_input"),
    ],
};

pub static D5NEXT: DeviceDescriptor = DeviceDescriptor {
    label: "D5 Next",
    hwmon_name: "d5next",
    impact: "pump speed is not being controlled and coolant temperature may be unavailable",
    channels: &[
        Channel {
            name: "pump",
            label: Some("Pump"),
            pwm: "pwm1",
            rpm_input: "fan1_input",
            min_rpm: 500,
            check_from_duty: 0,
        },
        fan("fan", None, "pwm2", "fan2_input"),
    ],
};

// ---------------------------------------------------------------------------
// Device handle
// ---------------------------------------------------------------------------

/// Speed control through the kernel driver's hwmon `pwm*` attributes.
///
/// The kernel `aquacomputer_d5next` driver owns the device's HID interface and
/// rejects raw hidraw control reports from userspace (EINVAL), so all writes go
/// through sysfs instead.  The driver builds and sends the control report itself.
///
/// The hwmon directory is not stable: a USB reset re-registers the device
/// under a new `hwmonN`, and the old number may be reused by something else.
/// [`AqcDevice::locate`] re-checks it every cycle.
pub struct AqcDevice {
    pub desc: &'static DeviceDescriptor,
    dir: Option<PathBuf>,
}

impl AqcDevice {
    pub fn new(desc: &'static DeviceDescriptor) -> Self {
        AqcDevice { desc, dir: None }
    }

    /// Make sure the handle points at the device's current hwmon directory,
    /// searching again if it has moved or vanished.  Returns `Ok(true)` when
    /// the device was (re)discovered on this call.
    pub fn locate(&mut self) -> Result<bool> {
        if let Some(dir) = &self.dir {
            if hwmon_name_is(dir, self.desc.hwmon_name) {
                return Ok(false);
            }
            self.dir = None;
        }

        let entries = fs::read_dir("/sys/class/hwmon")
            .map_err(|e| anyhow!("cannot read /sys/class/hwmon: {e}"))?;
        for entry in entries.flatten() {
            let dir = entry.path();
            if hwmon_name_is(&dir, self.desc.hwmon_name) {
                self.dir = Some(dir);
                return Ok(true);
            }
        }
        Err(anyhow!("hwmon device '{}' not found", self.desc.hwmon_name))
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn require_dir(&self) -> Result<&Path> {
        self.dir()
            .ok_or_else(|| anyhow!("hwmon device '{}' not found", self.desc.hwmon_name))
    }

    /// Read an integer hwmon attribute such as `temp1_input` or `fan1_input`.
    pub fn read_input(&self, file: &str) -> Result<i64> {
        let path = self.require_dir()?.join(file);
        let raw = fs::read_to_string(&path).map_err(|e| anyhow!("read {file}: {e}"))?;
        raw.trim()
            .parse::<i64>()
            .map_err(|e| anyhow!("parse {file} {:?}: {e}", raw.trim()))
    }

    /// Set every channel the descriptor knows about.  Channels not listed in
    /// `speeds` get `fallback_pct` (use 100 as a safe "full speed" default for
    /// any channel you don't actively control).
    ///
    /// Every channel is attempted even if an earlier one fails, so one bad
    /// write cannot leave the remaining channels stale.  Returns an error that
    /// lists each failed channel.
    pub fn set_speeds(&mut self, speeds: &[(&str, u8)], fallback_pct: u8) -> Result<()> {
        let dir = self.require_dir()?.to_path_buf();
        let mut failures: Vec<String> = Vec::new();

        for ch in self.desc.channels {
            let duty = speeds
                .iter()
                .find(|(name, _)| *name == ch.name)
                .map(|(_, d)| *d)
                .unwrap_or(fallback_pct)
                .min(100);

            let pwm = duty_to_pwm(duty);
            debug!("  {} → {duty}% (pwm {pwm})", ch.name);

            if let Err(e) = fs::write(dir.join(ch.pwm), pwm.to_string()) {
                failures.push(format!("{} ({}): {e}", ch.name, ch.pwm));
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(anyhow!("pwm write failed: {}", failures.join("; ")))
        }
    }

    /// Read the measured speed of every labelled channel.  `speeds` holds
    /// the duties commanded this cycle; pass an empty slice when the device
    /// could not be driven.  Speeds are read either way, but only driven
    /// channels are checked for stalls.
    pub fn read_channels(&self, speeds: &[(&str, u8)]) -> Vec<ChannelReading> {
        self.desc
            .channels
            .iter()
            .filter(|ch| ch.label.is_some())
            .map(|ch| {
                let duty = speeds.iter().find(|(n, _)| *n == ch.name).map(|(_, d)| *d);
                let rpm = self.read_input(ch.rpm_input).map_err(|e| e.to_string());
                ChannelReading { channel: ch, device: self.desc.label, duty, rpm }
            })
            .collect()
    }
}

pub struct ChannelReading {
    pub channel: &'static Channel,
    pub device: &'static str,
    /// Duty commanded this cycle, `None` if the channel was not driven.
    pub duty: Option<u8>,
    pub rpm: std::result::Result<i64, String>,
}

impl ChannelReading {
    /// A message if this driven channel is stalled or its speed is unreadable.
    pub fn fault(&self) -> Option<String> {
        let duty = self.duty?;
        let name = self.channel.name;
        match &self.rpm {
            Ok(rpm) if is_stalled(self.channel, duty, *rpm) => Some(format!(
                "{name} at {rpm} RPM while set to {duty}% (expected at least {} RPM)",
                self.channel.min_rpm
            )),
            Ok(_) => None,
            Err(e) => Some(format!("{name} speed unreadable: {e}")),
        }
    }
}

fn hwmon_name_is(dir: &Path, want: &str) -> bool {
    fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim() == want)
}

fn is_stalled(ch: &Channel, duty: u8, rpm: i64) -> bool {
    duty >= ch.check_from_duty && rpm < ch.min_rpm as i64
}

/// Convert a 0–100 duty percentage to the hwmon 0–255 pwm scale (rounded).
fn duty_to_pwm(duty: u8) -> u8 {
    ((duty as u16 * 255 + 50) / 100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duty_maps_to_pwm_range() {
        assert_eq!(duty_to_pwm(0), 0);
        assert_eq!(duty_to_pwm(100), 255);
        assert_eq!(duty_to_pwm(50), 128);
        assert_eq!(duty_to_pwm(80), 204);
    }

    #[test]
    fn pump_stall_is_checked_at_any_duty() {
        let pump = &D5NEXT.channels[0];
        assert!(is_stalled(pump, 5, 0));
        assert!(is_stalled(pump, 5, 499));
        assert!(!is_stalled(pump, 5, 2300));
    }

    #[test]
    fn fan_stall_ignored_at_low_duty() {
        let f = &QUADRO.channels[0];
        assert!(!is_stalled(f, 10, 0));
        assert!(is_stalled(f, 20, 0));
        assert!(!is_stalled(f, 20, 540));
    }
}
