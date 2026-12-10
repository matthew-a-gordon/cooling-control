//! The status file: a JSON snapshot that desktop widgets read.
//!
//! This file is the whole interface between the daemon and any frontend
//! (GNOME Shell extension, Waybar module, ...).  Its format is documented in
//! `docs/status-file.md`; bump `VERSION` on any incompatible change.

use crate::aquacomputer::ChannelReading;
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub const VERSION: u32 = 1;
const DEFAULT_PATH: &str = "/run/cooling-control/status.json";

/// Readers should treat a snapshot older than this many seconds as stale
/// (daemon stopped or hung).  A cycle with a timing-out device can take
/// several seconds, so this is well above the normal 2 s interval.
const STALE_AFTER_SECS: u64 = 30;

#[derive(Serialize)]
pub struct Status {
    pub version: u32,
    /// Unix time (seconds) this snapshot was written.
    pub updated: u64,
    pub stale_after: u64,
    pub temperatures: Vec<Temperature>,
    pub channels: Vec<Channel>,
    pub faults: Vec<Fault>,
}

#[derive(Serialize)]
pub struct Temperature {
    pub id: &'static str,
    pub label: &'static str,
    /// Smoothed reading in °C, `null` if the sensor is unavailable.
    pub celsius: Option<f64>,
    /// Emergency-shutdown limit in °C.  Warnings start at 90% of it.
    pub limit: f64,
}

#[derive(Serialize)]
pub struct Channel {
    pub id: &'static str,
    pub label: &'static str,
    pub device: &'static str,
    /// Duty commanded this cycle (0–100), `null` if the device is unreachable.
    pub duty: Option<u8>,
    /// Measured speed, `null` if unreadable.
    pub rpm: Option<i64>,
}

#[derive(Serialize)]
pub struct Fault {
    pub summary: String,
    pub detail: String,
}

impl Status {
    pub fn new() -> Self {
        let updated = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Status {
            version: VERSION,
            updated,
            stale_after: STALE_AFTER_SECS,
            temperatures: Vec::new(),
            channels: Vec::new(),
            faults: Vec::new(),
        }
    }

    pub fn temperature(&mut self, id: &'static str, label: &'static str, celsius: Option<f64>, limit: f64) {
        let celsius = celsius.map(|c| (c * 10.0).round() / 10.0);
        self.temperatures.push(Temperature { id, label, celsius, limit });
    }

    pub fn channels(&mut self, readings: &[ChannelReading]) {
        for r in readings {
            self.channels.push(Channel {
                id: r.channel.name,
                label: r.channel.label.unwrap_or(r.channel.name),
                device: r.device,
                duty: r.duty,
                rpm: r.rpm.as_ref().ok().copied(),
            });
        }
    }

    pub fn fault(&mut self, summary: &str, detail: &str) {
        self.faults.push(Fault { summary: summary.to_string(), detail: detail.to_string() });
    }

    /// Write the snapshot atomically (temp file + rename) so readers never
    /// see a half-written file.
    pub fn write(&self) -> Result<()> {
        let path = path();
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).context("serialize status")?;
        std::fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("rename to {}", path.display()))
    }
}

/// `COOLING_CONTROL_STATUS` overrides the location, for running the daemon
/// outside systemd.
pub fn path() -> PathBuf {
    std::env::var_os("COOLING_CONTROL_STATUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PATH))
}
