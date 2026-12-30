//! Active-usage discharging ETA and charging-to-full ETA estimator.
//!
//! Accumulates **awake/online** seconds only while the mouse is active, so
//! idle sleep time never skews the discharging rate. Learns an exponentially
//! weighted moving average (EWMA) of active seconds per 1% discharged and
//! seconds per 1% charged, persisted per device in `battery-stats.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use openlogi_core::device::{BatteryInfo, BatteryStatus};
use serde::{Deserialize, Serialize};

/// EWMA smoothing factor for newly observed percentage transitions.
const EWMA_ALPHA: f64 = 0.30;
/// Minimum plausible active seconds per 1% discharge (1 minute/%, i.e. ~1.6h full).
const MIN_DISCHARGE_SECS_PER_PCT: f64 = 60.0;
/// Maximum plausible active seconds per 1% discharge (10 hours/%, i.e. ~1000h full).
const MAX_DISCHARGE_SECS_PER_PCT: f64 = 36_000.0;
/// Minimum plausible seconds per 1% charge (10s/%, i.e. ~16m full).
const MIN_CHARGE_SECS_PER_PCT: f64 = 10.0;
/// Maximum plausible seconds per 1% charge (30m/%, i.e. ~50h full).
const MAX_CHARGE_SECS_PER_PCT: f64 = 1_800.0;

/// Learned per-device battery rates persisted across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceRates {
    /// Learned active awake seconds per 1% battery discharged.
    pub discharge_secs_per_pct: Option<f64>,
    /// Number of discharging transitions observed.
    pub discharge_samples: u64,
    /// Learned seconds per 1% battery charged.
    pub charge_secs_per_pct: Option<f64>,
    /// Number of charging transitions observed.
    pub charge_samples: u64,
}

/// On-disk store mapping device name to its learned rates.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatsStore {
    pub devices: BTreeMap<String, DeviceRates>,
}

impl StatsStore {
    /// Load persisted rates from `path`, returning an empty store when absent.
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Save persisted rates atomically to `path`.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("create stats dir {}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(self).context("serialize battery stats")?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body).with_context(|| format!("write temp stats {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("commit stats {}", path.display()))?;
        Ok(())
    }
}

/// Live per-session accumulator tracking active-only time between percentage ticks.
#[derive(Debug, Clone)]
struct LiveSegment {
    device: String,
    charging: bool,
    start_pct: u8,
    /// Active seconds accumulated since `start_pct` was first observed.
    accumulated_secs: f64,
    /// Timestamp when the current uninterrupted online window started (`None` while asleep/offline).
    online_since: Option<Instant>,
}

/// Battery ETA estimator combining persisted per-device EWMA rates with live
/// active-only session tracking.
#[derive(Debug, Clone)]
pub struct EtaTracker {
    store: StatsStore,
    live: Option<LiveSegment>,
}

/// Human-readable ETA summary for the tray dropdown and tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtaEstimate {
    /// Mouse is discharging; `Duration` is estimated active awake time remaining.
    ActiveRemaining(Duration),
    /// Mouse is charging; `Duration` is estimated time until 100%.
    UntilFull(Duration),
    /// Battery is full (`100%` / `BatteryStatus::Full`).
    Full,
    /// Charging fault reported by firmware.
    Fault,
    /// Not enough percentage transitions observed yet to estimate reliably.
    Estimating,
}

impl EtaEstimate {
    /// Concise display string for menu items and tooltips.
    #[must_use]
    pub fn format_label(&self) -> String {
        match self {
            Self::ActiveRemaining(dur) => format!("~{} active left", format_duration(*dur)),
            Self::UntilFull(dur) => format!("~{} to full", format_duration(*dur)),
            Self::Full => "Fully charged".to_owned(),
            Self::Fault => "Charging fault".to_owned(),
            Self::Estimating => "Estimating…".to_owned(),
        }
    }
}

impl EtaTracker {
    /// Create a tracker seeded from `store`.
    #[must_use]
    pub fn new(store: StatsStore) -> Self {
        Self { store, live: None }
    }

    /// Reference to the persistable rate store.
    #[must_use]
    pub fn store(&self) -> &StatsStore {
        &self.store
    }

    /// Pause active-time accumulation when the mouse sleeps, powers off, or
    /// disconnects. Does not discard the current segment so active time across
    /// multiple wake sessions sums accurately until the next `%` tick.
    pub fn mark_offline(&mut self, now: Instant) {
        if let Some(seg) = &mut self.live
            && let Some(since) = seg.online_since.take()
        {
            seg.accumulated_secs += now.saturating_duration_since(since).as_secs_f64();
        }
    }

    /// Record an online battery observation. Returns `true` if learned rates
    /// changed and should be persisted to disk.
    pub fn observe(&mut self, device: &str, info: &BatteryInfo, now: Instant) -> bool {
        let is_charging = matches!(
            info.status,
            BatteryStatus::Charging | BatteryStatus::ChargingSlow
        );
        let is_discharging = info.status == BatteryStatus::Discharging;

        let Some(pct) = info.percentage.map(|p| p.min(100)) else {
            // Keep online clock ticking if same device/mode, else pause.
            self.mark_offline(now);
            return false;
        };

        if !is_charging && !is_discharging {
            // Full / Error / Unknown ends the active transition segment.
            self.live = None;
            return false;
        }

        let mut updated_rates = false;

        match &mut self.live {
            Some(seg) if seg.device == device && seg.charging == is_charging => {
                // Accumulate elapsed online time since last observation (if we were online).
                if let Some(since) = seg.online_since.replace(now) {
                    seg.accumulated_secs += now.saturating_duration_since(since).as_secs_f64();
                }

                // Check for a monotonic percentage change in the expected direction.
                let delta_pct = if is_charging {
                    pct.checked_sub(seg.start_pct)
                } else {
                    seg.start_pct.checked_sub(pct)
                };

                match delta_pct {
                    Some(0) => {}
                    Some(delta) => {
                        let secs_per_pct = seg.accumulated_secs / f64::from(delta);
                        let rates = self.store.devices.entry(device.to_owned()).or_default();
                        if is_charging {
                            if (MIN_CHARGE_SECS_PER_PCT..=MAX_CHARGE_SECS_PER_PCT)
                                .contains(&secs_per_pct)
                            {
                                rates.charge_secs_per_pct =
                                    Some(ewma(rates.charge_secs_per_pct, secs_per_pct));
                                rates.charge_samples = rates.charge_samples.saturating_add(1);
                                updated_rates = true;
                            }
                        } else if (MIN_DISCHARGE_SECS_PER_PCT..=MAX_DISCHARGE_SECS_PER_PCT)
                            .contains(&secs_per_pct)
                        {
                            rates.discharge_secs_per_pct =
                                Some(ewma(rates.discharge_secs_per_pct, secs_per_pct));
                            rates.discharge_samples = rates.discharge_samples.saturating_add(1);
                            updated_rates = true;
                        }
                        // Reset segment from the new percentage.
                        seg.start_pct = pct;
                        seg.accumulated_secs = 0.0;
                    }
                    None => {
                        // Percentage jumped backwards (e.g. voltage bounce after unplug);
                        // restart segment cleanly without corrupting learned rates.
                        seg.start_pct = pct;
                        seg.accumulated_secs = 0.0;
                    }
                }
            }
            _ => {
                self.live = Some(LiveSegment {
                    device: device.to_owned(),
                    charging: is_charging,
                    start_pct: pct,
                    accumulated_secs: 0.0,
                    online_since: Some(now),
                });
            }
        }

        updated_rates
    }

    /// Compute the current ETA estimate for `device` given its latest `info`.
    #[must_use]
    pub fn estimate(&self, device: &str, info: &BatteryInfo) -> EtaEstimate {
        match info.status {
            BatteryStatus::Error => return EtaEstimate::Fault,
            BatteryStatus::Full => return EtaEstimate::Full,
            _ => {}
        }

        let Some(pct) = info.percentage.map(|p| p.min(100)) else {
            return EtaEstimate::Estimating;
        };

        let rates = self.store.devices.get(device);
        match info.status {
            BatteryStatus::Charging | BatteryStatus::ChargingSlow => {
                if pct >= 100 {
                    return EtaEstimate::Full;
                }
                let remaining_pct = f64::from(100 - pct);
                match rates.and_then(|r| r.charge_secs_per_pct) {
                    Some(secs_per_pct) => {
                        EtaEstimate::UntilFull(secs_to_duration(remaining_pct * secs_per_pct))
                    }
                    None => EtaEstimate::Estimating,
                }
            }
            BatteryStatus::Discharging | BatteryStatus::Unknown => {
                match rates.and_then(|r| r.discharge_secs_per_pct) {
                    Some(secs_per_pct) => EtaEstimate::ActiveRemaining(secs_to_duration(
                        f64::from(pct) * secs_per_pct,
                    )),
                    None => EtaEstimate::Estimating,
                }
            }
            BatteryStatus::Full => EtaEstimate::Full,
            BatteryStatus::Error => EtaEstimate::Fault,
        }
    }
}

fn ewma(previous: Option<f64>, sample: f64) -> f64 {
    match previous {
        Some(prev) => EWMA_ALPHA * sample + (1.0 - EWMA_ALPHA) * prev,
        None => sample,
    }
}

fn secs_to_duration(secs: f64) -> Duration {
    if !secs.is_finite() || secs <= 0.0 {
        return Duration::ZERO;
    }
    Duration::from_secs(secs.round() as u64)
}

/// Format a duration compactly (`42m`, `3h 15m`, `68h`).
#[must_use]
pub fn format_duration(duration: Duration) -> String {
    let total_mins = duration.as_secs().div_ceil(60);
    if total_mins < 60 {
        return format!("{total_mins}m");
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if hours >= 24 || mins == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {mins}m")
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

    use super::{EtaEstimate, EtaTracker, StatsStore, format_duration};

    fn reading(pct: u8, status: BatteryStatus) -> BatteryInfo {
        BatteryInfo {
            percentage: Some(pct),
            level: BatteryLevel::Good,
            status,
        }
    }

    #[test]
    fn active_discharge_excludes_sleep_time() {
        let mut tracker = EtaTracker::new(StatsStore::default());
        let t0 = Instant::now();

        assert!(!tracker.observe("G305 X", &reading(58, BatteryStatus::Discharging), t0));
        assert_eq!(
            tracker.estimate("G305 X", &reading(58, BatteryStatus::Discharging)),
            EtaEstimate::Estimating
        );

        // Mouse is awake for 30 minutes, then sleeps for 5 hours.
        let t_sleep = t0 + Duration::from_secs(1800);
        tracker.mark_offline(t_sleep);

        let t_wake = t_sleep + Duration::from_secs(5 * 3600);
        assert!(!tracker.observe("G305 X", &reading(58, BatteryStatus::Discharging), t_wake));

        // Awake another 30 minutes -> drops to 57% after 60m active (NOT 6h wall time).
        let t_drop = t_wake + Duration::from_secs(1800);
        assert!(tracker.observe("G305 X", &reading(57, BatteryStatus::Discharging), t_drop));

        // 57% * 1h/% = 57h active remaining.
        let est = tracker.estimate("G305 X", &reading(57, BatteryStatus::Discharging));
        assert_eq!(
            est,
            EtaEstimate::ActiveRemaining(Duration::from_secs(57 * 3600))
        );
        assert_eq!(est.format_label(), "~57h active left");
    }

    #[test]
    fn charging_rate_estimates_time_to_full() {
        let mut tracker = EtaTracker::new(StatsStore::default());
        let t0 = Instant::now();

        assert!(!tracker.observe("G305 X", &reading(60, BatteryStatus::Charging), t0));
        // Climbs 2% in 2 minutes -> 60s/%.
        let t1 = t0 + Duration::from_secs(120);
        assert!(tracker.observe("G305 X", &reading(62, BatteryStatus::Charging), t1));

        // Remaining 38% * 60s = 38 minutes.
        let est = tracker.estimate("G305 X", &reading(62, BatteryStatus::Charging));
        assert_eq!(est, EtaEstimate::UntilFull(Duration::from_secs(38 * 60)));
        assert_eq!(est.format_label(), "~38m to full");
    }

    #[test]
    fn formats_durations_cleanly() {
        assert_eq!(format_duration(Duration::from_secs(90)), "2m");
        assert_eq!(format_duration(Duration::from_secs(45 * 60)), "45m");
        assert_eq!(
            format_duration(Duration::from_secs(3 * 3600 + 15 * 60)),
            "3h 15m"
        );
        assert_eq!(
            format_duration(Duration::from_secs(48 * 3600 + 20 * 60)),
            "48h"
        );
    }
}
