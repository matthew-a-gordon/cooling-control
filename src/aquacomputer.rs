use anyhow::{anyhow, Result};
use std::{fs, path::PathBuf};
use tracing::debug;

// ---------------------------------------------------------------------------
// Device descriptors
// ---------------------------------------------------------------------------

pub struct DeviceDescriptor {
    /// Value of the hwmon `name` file exposed by the kernel `aquacomputer_d5next` driver.
    pub hwmon_name: &'static str,
    /// Slice of (channel-name, pwm-file-name) pairs.
    pub channels: &'static [(&'static str, &'static str)],
}

pub static QUADRO: DeviceDescriptor = DeviceDescriptor {
    hwmon_name: "quadro",
    channels: &[
        ("fan1", "pwm1"),
        ("fan2", "pwm2"),
        ("fan3", "pwm3"),
        ("fan4", "pwm4"),
    ],
};

pub static D5NEXT: DeviceDescriptor = DeviceDescriptor {
    hwmon_name: "d5next",
    channels: &[("pump", "pwm1"), ("fan", "pwm2")],
};

// ---------------------------------------------------------------------------
// Device handle
// ---------------------------------------------------------------------------

/// Speed control through the kernel driver's hwmon `pwm*` attributes.
///
/// The kernel `aquacomputer_d5next` driver owns the device's HID interface and
/// rejects raw hidraw control reports from userspace (EINVAL), so all writes go
/// through sysfs instead.  The driver builds and sends the control report itself.
pub struct AqcDevice {
    dir: PathBuf,
    desc: &'static DeviceDescriptor,
}

impl AqcDevice {
    /// Locate the hwmon directory for `desc`.  Returns an error if the kernel
    /// driver has not registered the device (non-fatal; caller stores `Option`).
    pub fn open(desc: &'static DeviceDescriptor) -> Result<Self> {
        let entries = fs::read_dir("/sys/class/hwmon")
            .map_err(|e| anyhow!("cannot read /sys/class/hwmon: {e}"))?;

        for entry in entries.flatten() {
            let dir = entry.path();
            if let Ok(name) = fs::read_to_string(dir.join("name")) {
                if name.trim() == desc.hwmon_name {
                    return Ok(AqcDevice { dir, desc });
                }
            }
        }
        Err(anyhow!("hwmon device '{}' not found", desc.hwmon_name))
    }

    /// Set every channel the descriptor knows about.  Channels not listed in
    /// `speeds` get `fallback_pct` (use 100 as a safe "full speed" default for
    /// any channel you don't actively control).
    ///
    /// Every channel is attempted even if an earlier one fails, so one bad
    /// write cannot leave the remaining channels stale.  Returns an error that
    /// lists each failed channel.
    pub fn set_speeds(&mut self, speeds: &[(&str, u8)], fallback_pct: u8) -> Result<()> {
        let mut failures: Vec<String> = Vec::new();

        for (ch_name, pwm_file) in self.desc.channels {
            let duty = speeds
                .iter()
                .find(|(name, _)| *name == *ch_name)
                .map(|(_, d)| *d)
                .unwrap_or(fallback_pct)
                .min(100);

            let pwm = duty_to_pwm(duty);
            debug!("  {ch_name} → {duty}% (pwm {pwm})");

            if let Err(e) = fs::write(self.dir.join(pwm_file), pwm.to_string()) {
                failures.push(format!("{ch_name} ({pwm_file}): {e}"));
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(anyhow!("pwm write failed: {}", failures.join("; ")))
        }
    }
}

/// Convert a 0–100 duty percentage to the hwmon 0–255 pwm scale (rounded).
fn duty_to_pwm(duty: u8) -> u8 {
    ((duty as u16 * 255 + 50) / 100) as u8
}

#[cfg(test)]
mod tests {
    use super::duty_to_pwm;

    #[test]
    fn duty_maps_to_pwm_range() {
        assert_eq!(duty_to_pwm(0), 0);
        assert_eq!(duty_to_pwm(100), 255);
        assert_eq!(duty_to_pwm(50), 128);
        assert_eq!(duty_to_pwm(80), 204);
    }
}
