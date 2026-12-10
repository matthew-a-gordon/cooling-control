use crate::alerts::{Alerts, Event};
use std::{
    collections::HashMap,
    os::unix::{fs::MetadataExt, process::CommandExt},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tracing::{debug, error, info, warn};

const APP_NAME: &str = "cooling-control";

/// How often an ongoing fault is re-notified.  This also covers faults that
/// start before anyone logs in: the next reminder reaches the new session.
const REMIND_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy)]
pub enum Urgency {
    Normal,
    Critical,
}

impl Urgency {
    fn as_str(self) -> &'static str {
        match self {
            Urgency::Normal => "normal",
            Urgency::Critical => "critical",
        }
    }
}

// ---------------------------------------------------------------------------
// Desktop notifications
// ---------------------------------------------------------------------------

/// Send a desktop notification to every logged-in user session.
///
/// The daemon runs as root under systemd, so there is no ambient session
/// bus.  For each `/run/user/<uid>` with uid >= 1000 we run `notify-send` as
/// that user (the runtime directory is mode 0700, so root without
/// CAP_DAC_OVERRIDE cannot reach the bus socket itself).
///
/// `notify-send` runs in the background so a stuck D-Bus cannot stall the
/// control loop.  Every delivery failure is logged at ERROR.
pub fn desktop(summary: &str, body: &str, urgency: Urgency) {
    let entries = match std::fs::read_dir("/run/user") {
        Ok(e) => e,
        Err(e) => {
            error!(
                "Cannot deliver desktop notification: /run/user unreadable ({e}); \
                 check the unit's ProtectHome setting. Undelivered: {summary}: {body}"
            );
            return;
        }
    };

    let mut sessions = 0;
    for entry in entries.flatten() {
        let Ok(uid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if uid < 1000 {
            continue; // system accounts such as the gdm greeter
        }
        let runtime_dir = entry.path();
        let gid = match std::fs::metadata(&runtime_dir) {
            Ok(m) => m.gid(),
            Err(e) => {
                error!("Cannot stat {}: {e}", runtime_dir.display());
                continue;
            }
        };
        sessions += 1;

        let spawned = Command::new("notify-send")
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}/bus", runtime_dir.display()),
            )
            .args([
                "--urgency",
                urgency.as_str(),
                "--app-name",
                APP_NAME,
                summary,
                body,
            ])
            .uid(uid)
            .gid(gid)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();

        match spawned {
            Ok(child) => {
                std::thread::spawn(move || match child.wait_with_output() {
                    Ok(out) if out.status.success() => {}
                    Ok(out) => error!(
                        "notify-send for uid {uid} failed ({}): {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                    Err(e) => error!("notify-send for uid {uid}: {e}"),
                });
            }
            Err(e) => error!("Cannot run notify-send for uid {uid}: {e}"),
        }
    }

    if sessions == 0 {
        debug!("No user sessions to notify: {summary}");
    }
}

// ---------------------------------------------------------------------------
// Fault alerting
// ---------------------------------------------------------------------------

/// Logs and notifies fault conditions without repeating them every cycle.
/// See [`Alerts`] for the timing rules.
pub struct Alerter {
    alerts: Alerts,
    /// Latest (summary, detail) of each failing condition, by key.
    messages: HashMap<String, (String, String)>,
}

impl Alerter {
    pub fn new() -> Self {
        Alerter { alerts: Alerts::new(REMIND_EVERY), messages: HashMap::new() }
    }

    /// Faults that have been notified and not yet cleared, sorted by key.
    pub fn active(&self) -> Vec<(&str, &str)> {
        let mut keys: Vec<&String> =
            self.messages.keys().filter(|k| self.alerts.is_notified(k)).collect();
        keys.sort();
        keys.into_iter()
            .map(|k| {
                let (summary, detail) = &self.messages[k];
                (summary.as_str(), detail.as_str())
            })
            .collect()
    }

    /// Report that the condition `key` is failing this cycle.  It is
    /// notified at critical urgency after `min_streak` consecutive failures,
    /// then again every 10 minutes until [`Alerter::clear`] is called.
    pub fn fault(&mut self, key: &str, summary: &str, detail: &str, min_streak: u32) {
        self.messages.insert(key.to_string(), (summary.to_string(), detail.to_string()));
        match self.alerts.fail(key, Instant::now(), min_streak) {
            Some(Event::Pending) => warn!("{summary}: {detail}"),
            Some(Event::Raised) => {
                error!("{summary}: {detail}");
                desktop(summary, detail, Urgency::Critical);
            }
            Some(Event::Reminder) => {
                error!("{summary} (ongoing): {detail}");
                desktop(&format!("{summary} (ongoing)"), detail, Urgency::Critical);
            }
            Some(Event::Recovered) | None => debug!("{summary}: {detail}"),
        }
    }

    /// Report that the condition `key` is healthy this cycle.  If it had been
    /// notified as a fault, `summary` and `detail` go out as the recovery notice.
    pub fn clear(&mut self, key: &str, summary: &str, detail: &str) {
        self.messages.remove(key);
        if self.alerts.ok(key) == Some(Event::Recovered) {
            info!("{summary}: {detail}");
            desktop(summary, detail, Urgency::Normal);
        }
    }
}

// ---------------------------------------------------------------------------
// Temperature thresholds
// ---------------------------------------------------------------------------

/// A warning clears only once the temperature falls below this fraction of
/// its limit, so a reading hovering at the 90% line does not flap.
pub const WARNING_CLEAR_FRACTION: f64 = 0.85;

pub enum TempStatus {
    Ok,
    /// >= 90 % of limit — issue a warning notification
    Warning { sensor: &'static str, temp: f64, limit: f64 },
    /// >= limit — trigger emergency response
    Critical { sensor: &'static str, temp: f64, limit: f64 },
}

/// Classify a temperature reading against its configured limit.
pub fn check(sensor: &'static str, temp: f64, limit: f64) -> TempStatus {
    if temp >= limit {
        TempStatus::Critical { sensor, temp, limit }
    } else if temp >= limit * 0.9 {
        TempStatus::Warning { sensor, temp, limit }
    } else {
        TempStatus::Ok
    }
}

// ---------------------------------------------------------------------------
// Emergency shutdown
// ---------------------------------------------------------------------------

/// Log the reason at ERROR, send a critical notification, then issue an
/// immediate `systemctl poweroff`.  This function does not return.
pub fn emergency_shutdown(reason: &str) -> ! {
    error!("EMERGENCY SHUTDOWN — {reason}");
    desktop("EMERGENCY SHUTDOWN: cooling-control", reason, Urgency::Critical);
    // Give notify-send a moment to deliver before the session goes away.
    std::thread::sleep(Duration::from_millis(500));
    match Command::new("systemctl").args(["poweroff", "--no-wall"]).status() {
        Ok(s) if s.success() => {}
        Ok(s) => error!("systemctl poweroff exited {s}"),
        Err(e) => error!("Cannot run systemctl poweroff: {e}"),
    }
    // Give the OS a moment to process the poweroff request.
    std::thread::sleep(Duration::from_secs(5));
    error!("systemctl poweroff did not terminate the process — exiting");
    std::process::exit(1);
}
