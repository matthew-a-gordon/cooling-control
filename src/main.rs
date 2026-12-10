mod alerts;
mod aquacomputer;
mod config;
mod control;
mod logging;
mod notify;
mod sensors;
mod signal;
mod status;

use aquacomputer::{AqcDevice, D5NEXT, QUADRO};
use notify::{Alerter, TempStatus, Urgency};
use std::{sync::atomic::Ordering, thread, time::Duration};
use tracing::{error, info, warn};

/// Consecutive failing cycles before each kind of fault is notified.  One
/// cycle is `monitoring.interval` seconds plus device write time.
const DEVICE_STREAK: u32 = 2;
const SPEED_STREAK: u32 = 3;
const SENSOR_STREAK: u32 = 2;

fn main() {
    let _log_guard = logging::init();

    if std::env::args().any(|a| a == "--test-notify") {
        notify::desktop(
            "cooling-control test",
            "Desktop notifications from cooling-control are working.",
            Urgency::Normal,
        );
        // notify-send runs in the background; wait so its errors get logged.
        thread::sleep(Duration::from_secs(3));
        return;
    }

    install_panic_hook();

    let (config, config_error) = match config::load("/etc/cooling-control/config.json") {
        Ok(c) => (c, None),
        Err(e) => (config::defaults(), Some(format!("{e:#}"))),
    };

    let running = signal::install();
    let sensor_paths = sensors::SensorPaths::discover();
    let nvml_ctx = sensors::NvmlContext::init();

    let mut alerter = Alerter::new();
    let mut quadro = AqcDevice::new(&QUADRO);
    let mut d5next = AqcDevice::new(&D5NEXT);
    let mut status_write_failing = false;

    let mut smoothing = control::SmoothingState::new();
    let alpha  = config.monitoring.smoothing_factor;
    let limits = &config.temperature_limits;

    info!("Starting temperature monitoring");
    // Only reaches someone when the service restarts mid-session (after an
    // install or a crash); at boot nobody is logged in yet.
    notify::desktop(
        "Cooling control started",
        "Monitoring temperatures and controlling the pump and fans.",
        Urgency::Normal,
    );

    while running.load(Ordering::Relaxed) {
        if let Some(ref e) = config_error {
            alerter.fault(
                "config",
                "Cooling config invalid",
                &format!("{e}. Running on built-in defaults."),
                1,
            );
        }

        // ── Device discovery (follows the devices across USB resets) ────────
        let mut quadro_fault = locate(&mut quadro);
        let mut d5_fault     = locate(&mut d5next);

        // ── Sensor reads ─────────────────────────────────────────────────────
        let raw_cpu     = sensors::read_cpu(&sensor_paths);
        let raw_gpu     = nvml_ctx.as_ref().and_then(|n| n.gpu_temp());
        let raw_coolant = d5_fault.is_none().then(|| sensors::read_coolant(&d5next)).flatten();
        let raw_nic     = sensors::read_nic(&sensor_paths);

        // ── Smoothing ────────────────────────────────────────────────────────
        // CPU/GPU use alpha*0.5 (extra damping for noisy sensors).
        let cpu     = raw_cpu    .map(|t| smoothing.cpu        .update(t, alpha * 0.5));
        let gpu     = raw_gpu    .map(|t| smoothing.gpu        .update(t, alpha * 0.5));
        let coolant = raw_coolant.map(|t| smoothing.coolant    .update(t, alpha));
        let nic     = raw_nic    .map(|t| smoothing.motherboard.update(t, alpha));

        // ── Log ──────────────────────────────────────────────────────────────
        info!(
            "Temps - CPU: {}, GPU: {}, Coolant: {}, MB: {}",
            fmt_temp(cpu), fmt_temp(gpu), fmt_temp(coolant), fmt_temp(nic),
        );

        // ── Fault / missing-sensor safeguard ─────────────────────────────────
        // If any primary control sensor is unavailable we can't make an
        // informed speed decision.  Alert and fall through: the control
        // sections below substitute 100% for every None input, ensuring fans
        // and pump run at full speed rather than staying at a stale value.
        for (sensor, val, impact) in [
            ("CPU",         cpu,     "fans/pump defaulting to 100%"),
            ("GPU",         gpu,     "pump defaulting to 100%"),
            ("Coolant",     coolant, "radiator fans defaulting to 100%"),
            ("Motherboard", nic,     "motherboard fan defaulting to 100%"),
        ] {
            let key = format!("sensor:{sensor}");
            if val.is_none() {
                alerter.fault(
                    &key,
                    &format!("Sensor fault: {sensor} temperature unavailable"),
                    impact,
                    SENSOR_STREAK,
                );
            } else {
                alerter.clear(
                    &key,
                    &format!("Sensor recovered: {sensor} temperature"),
                    &format!("Reading again: {}", fmt_temp(val)),
                );
            }
        }

        // ── Temperature threshold checks ──────────────────────────────────────
        let checks: &[(&'static str, Option<f64>, f64)] = &[
            ("CPU",         cpu,     limits.cpu_max),
            ("GPU",         gpu,     limits.gpu_max),
            ("Coolant",     coolant, limits.coolant_max),
            ("Motherboard", nic,     limits.motherboard_max),
        ];

        let mut critical: Option<String> = None;

        for &(sensor, temp_opt, limit) in checks {
            let Some(temp) = temp_opt else { continue };
            let key = format!("temp:{sensor}");
            match notify::check(sensor, temp, limit) {
                TempStatus::Ok => {
                    if temp < limit * notify::WARNING_CLEAR_FRACTION {
                        alerter.clear(
                            &key,
                            &format!("Temperature normal: {sensor}"),
                            &format!("{temp:.1}°C (limit {limit:.1}°C)"),
                        );
                    }
                }

                TempStatus::Warning { sensor, temp, limit } => {
                    let msg = format!(
                        "{sensor} temperature {temp:.1}°C is approaching limit {limit:.1}°C \
                         ({:.0}%)",
                        temp / limit * 100.0
                    );
                    alerter.fault(&key, &format!("Temperature warning: {sensor}"), &msg, 1);
                }

                TempStatus::Critical { sensor, temp, limit } => {
                    // Record the first critical breach; we'll handle it after
                    // this loop so all warnings are still emitted first.
                    critical.get_or_insert_with(|| {
                        format!(
                            "{sensor} temperature {temp:.1}°C has reached limit {limit:.1}°C"
                        )
                    });
                }
            }
        }

        // If any sensor is critical: ramp everything to 100%, then shut down.
        if let Some(ref reason) = critical {
            error!("Critical temperature limit reached — setting all cooling to 100% and powering off");
            full_speed(&mut quadro);
            full_speed(&mut d5next);
            thread::sleep(Duration::from_millis(400)); // let USB writes land
            notify::emergency_shutdown(reason);
        }

        // ── Quadro: radiator fans (1+2), motherboard fan (3), fan4 default ───
        let mut quadro_channels = Vec::new();
        if quadro_fault.is_none() {
            let fan1_2 = coolant
                .map(|c| control::interpolate(&config.fan_curve.radiator_profile, c))
                .unwrap_or(100);
            let fan3 = nic
                .map(|n| control::interpolate(&config.fan_curve.motherboard_profile, n))
                .unwrap_or(100);
            let speeds = [("fan1", fan1_2), ("fan2", fan1_2), ("fan3", fan3)];

            match quadro.set_speeds(&speeds, 100) {
                Ok(()) => {
                    if coolant.is_some() {
                        info!("Set radiator fans (1+2) to {}% for {}", fan1_2, fmt_temp(coolant));
                    }
                    if nic.is_some() {
                        info!("Set motherboard fan (3) to {}% for {}", fan3, fmt_temp(nic));
                    }
                    quadro_channels = quadro.read_channels(&speeds);
                }
                Err(e) => quadro_fault = Some(e.to_string()),
            }

            thread::sleep(Duration::from_millis(200));
        }
        if quadro_channels.is_empty() {
            quadro_channels = quadro.read_channels(&[]);
        }
        report_device(&mut alerter, &quadro, quadro_fault, &quadro_channels);

        // ── D5 Next: pump (max CPU/GPU temp), D5 fan default ─────────────────
        let mut d5_channels = Vec::new();
        if d5_fault.is_none() {
            let pump = match (cpu, gpu) {
                (Some(c), Some(g)) => {
                    let max_temp = c.max(g);
                    let speed = control::interpolate(&config.pump_curve.profile, max_temp);
                    info!(
                        "Set pump to {}% for max temp {:.1}°C (CPU: {}, GPU: {})",
                        speed, max_temp, fmt_temp(cpu), fmt_temp(gpu)
                    );
                    speed
                }
                _ => 100,
            };
            let speeds = [("pump", pump)];

            match d5next.set_speeds(&speeds, 100) {
                Ok(()) => d5_channels = d5next.read_channels(&speeds),
                Err(e) => d5_fault = Some(e.to_string()),
            }
        }
        if d5_channels.is_empty() {
            d5_channels = d5next.read_channels(&[]);
        }
        report_device(&mut alerter, &d5next, d5_fault, &d5_channels);

        // ── Status file for desktop widgets ──────────────────────────────────
        let mut snapshot = status::Status::new();
        snapshot.temperature("cpu",         "CPU",         cpu,     limits.cpu_max);
        snapshot.temperature("gpu",         "GPU",         gpu,     limits.gpu_max);
        snapshot.temperature("coolant",     "Coolant",     coolant, limits.coolant_max);
        snapshot.temperature("motherboard", "Motherboard", nic,     limits.motherboard_max);
        snapshot.channels(&d5_channels);
        snapshot.channels(&quadro_channels);
        for (summary, detail) in alerter.active() {
            snapshot.fault(summary, detail);
        }
        match snapshot.write() {
            Ok(()) => status_write_failing = false,
            Err(e) if !status_write_failing => {
                warn!("Status file not updated, desktop widgets will show stale data: {e:#}");
                status_write_failing = true;
            }
            Err(_) => {}
        }

        thread::sleep(Duration::from_secs_f64(config.monitoring.interval));
    }

    // Nothing controls the hardware once we exit, so leave it at full speed
    // rather than at whatever the last curve value was.
    info!("Stopping — setting all fans and pump to 100%");
    full_speed(&mut quadro);
    full_speed(&mut d5next);
    info!("Shutdown complete");
}

/// Re-check where the device lives in sysfs.  Returns a fault message if it
/// cannot be found.
fn locate(dev: &mut AqcDevice) -> Option<String> {
    match dev.locate() {
        Ok(true) => {
            if let Some(dir) = dev.dir() {
                info!("Aquacomputer {} found at {}", dev.desc.label, dir.display());
            }
            None
        }
        Ok(false) => None,
        Err(e) => Some(e.to_string()),
    }
}

/// Alert or clear this cycle's communication and speed faults for one device.
fn report_device(
    alerter: &mut Alerter,
    dev: &AqcDevice,
    link_fault: Option<String>,
    channels: &[aquacomputer::ChannelReading],
) {
    let label = dev.desc.label;
    let link_key = format!("{}:link", dev.desc.hwmon_name);
    let speed_key = format!("{}:speed", dev.desc.hwmon_name);

    match link_fault {
        Some(e) => {
            alerter.fault(
                &link_key,
                &format!("Cooling fault: {label} not responding"),
                &format!("{e}. Until this clears, {}.", dev.desc.impact),
                DEVICE_STREAK,
            );
            // Speeds can't be checked without a working device; the link
            // alert already covers it.
            return;
        }
        None => alerter.clear(
            &link_key,
            &format!("Cooling recovered: {label} responding"),
            &format!("{label} accepts speed commands again."),
        ),
    }

    let speed_faults: Vec<String> = channels.iter().filter_map(|c| c.fault()).collect();
    if speed_faults.is_empty() {
        alerter.clear(
            &speed_key,
            &format!("Cooling recovered: {label} speeds normal"),
            "All controlled channels are spinning.",
        );
    } else {
        alerter.fault(
            &speed_key,
            &format!("Cooling fault: {label} speed check failed"),
            &speed_faults.join("; "),
            SPEED_STREAK,
        );
    }
}

/// Set every channel on `dev` to 100%, logging (not hiding) any failure.
fn full_speed(dev: &mut AqcDevice) {
    let _ = dev.locate();
    if let Err(e) = dev.set_speeds(&[], 100) {
        error!("Could not set {} to full speed: {e}", dev.desc.label);
    }
}

/// Report a panic on the desktop before the process dies; systemd restarts it.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        error!("cooling-control panicked: {info}");
        notify::desktop("Cooling fault: cooling-control crashed", &info.to_string(), Urgency::Critical);
        default_hook(info);
    }));
}

fn fmt_temp(t: Option<f64>) -> String {
    match t {
        Some(v) => format!("{v:.1}°C"),
        None    => "N/A".to_string(),
    }
}
