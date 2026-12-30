#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

//! Minimal standalone event-driven tray app and daemon that maps a Logitech
//! HID++ RGB device's battery level to its LED colour.
//!
//! Architecture:
//! - Uses `openlogi-hid` ONLY (IOKit HID on macOS, Win32 HID on Windows) — no
//!   network, no Accessibility tap, no Camera, no G HUB, no OpenLogi agent.
//! - Primary path is **event-driven**: subscribes to HID++ push broadcasts
//!   (`0x1004` UnifiedBattery / `0x1000` BatteryStatus, `0x1D4B`
//!   WirelessDeviceStatus, and receiver `0x41` connection events) plus OS
//!   USB/Bluetooth hotplug, so idle CPU and radio traffic are effectively zero.
//! - Deep sleep clears volatile RGB RAM on the mouse: on mouse wake/reconnect
//!   or receiver hotplug, the daemon immediately re-applies the battery colour.
//!   A host sleep is detected via wall-clock vs. monotonic drift and forces a
//!   re-apply on the next event or fallback tick.
//! - Native menu bar (macOS) / system tray (Windows) icon displays live battery
//!   percentage, active-usage discharging ETA, charging-to-full ETA, and
//!   persisted settings, with single-instance Hide / Show support.
//! - On Quit / `SIGINT` / `SIGTERM`, cleanly hands any `0x8071` RGB
//!   software-control lease back to firmware.

mod color;
mod config;
mod eta;
mod icon;
mod ipc;
mod log;
mod tray;

use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, ValueEnum};
use futures_lite::StreamExt as _;
use openlogi_core::color::Rgb;
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus, DeviceInventory};
use openlogi_hid::inventory::events::{HidppEventSource, event_channel};
use openlogi_hid::write::{LightingWrite, RgbControlLease, release_rgb_control};
use openlogi_hid::{
    ChannelRegistry, DeviceRoute, LightingMethod, SharedChannel, WeakSharedChannel,
};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use color::{ChargingMode, color_for_battery};
use config::{AppConfig, TrayDisplayMode};
use eta::{EtaTracker, StatsStore};
use ipc::ControlCommand;
use log::RotatingFileWriter;
use tray::{AppCommand, TrayHandle, TraySnapshot};

/// Brief settle after a mouse radio wake before sending an RGB write.
const WAKE_SETTLE: Duration = Duration::from_millis(150);
/// Brief settle after OS USB/Bluetooth hotplug before re-enumerating.
const HOTPLUG_SETTLE: Duration = Duration::from_millis(400);
/// Wall-vs-monotonic clock drift threshold indicating the host slept and woke.
const HOST_WAKE_DRIFT: Duration = Duration::from_secs(10);
/// Short repair interval when `Enumerator::retry_needed_last_tick()` reports
/// a transient probe miss or retiring channel.
const REPAIR_RETRY_DELAY: Duration = Duration::from_secs(2);
/// Maximum consecutive fast repair retries before deferring to events/fallback.
const MAX_REPAIR_RETRIES: u8 = 5;
/// Attempts `--once` makes to wake/read a sleeping device before failing.
const ONCE_ATTEMPTS: u8 = 4;
/// Pause between `--once` attempts.
const ONCE_RETRY_DELAY: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Method {
    /// Prefer 0x8070 then 0x8071 effects, falling back to 0x8081 then 0x8080.
    Auto,
    /// Force 0x8070 ColorLedEffects.
    Effects,
    /// Force 0x8080 PerKeyLighting.
    Perkey,
    /// Force 0x8081 PerKeyLighting2.
    Perkeyv2,
}

impl From<Method> for LightingMethod {
    fn from(m: Method) -> Self {
        match m {
            Method::Auto => Self::Auto,
            Method::Effects => Self::Effects,
            Method::Perkey => Self::PerKey,
            Method::Perkeyv2 => Self::PerKeyV2,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "logi-battery-rgb",
    version,
    about = "Event-driven standalone tray app and daemon that maps a Logitech HID++ RGB device's battery level to its LED colour."
)]
struct Cli {
    /// Optional case-insensitive substring of the device name to target (e.g. `g305`).
    /// Overrides `device` in `config.toml`.
    #[arg(long, value_name = "NAME")]
    device: Option<String>,

    /// Safety-net fallback check interval in seconds (min `5`).
    /// Overrides `fallback_secs` in `config.toml`.
    #[arg(long, value_parser = clap::value_parser!(u64).range(5..))]
    fallback_secs: Option<u64>,

    /// LED brightness percentage (`0`–`100`).
    /// Overrides `brightness` in `config.toml`.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    brightness: Option<u8>,

    /// How the LED behaves while charging.
    /// Overrides `charging` in `config.toml`.
    #[arg(long, value_enum)]
    charging: Option<ChargingMode>,

    /// Menu bar / tray icon display style (`icon-and-percent`, `icon-only`, `text-only`).
    /// Overrides `tray_display` in `config.toml`.
    #[arg(long, value_enum)]
    tray_display: Option<TrayDisplayMode>,

    /// Which HID++ lighting path to drive.
    #[arg(long, value_enum, default_value_t = Method::Auto)]
    method: Method,

    /// Run headless without a menu bar / system tray icon.
    #[arg(long, conflicts_with_all = ["show_tray", "hide_tray", "toggle_tray", "quit_running"])]
    no_tray: bool,

    /// Tell the running instance to show its menu bar / tray icon and exit.
    #[arg(long, conflicts_with_all = ["hide_tray", "toggle_tray", "quit_running", "once", "demo", "print_plist"])]
    show_tray: bool,

    /// Tell the running instance to hide its menu bar / tray icon and exit.
    #[arg(long, conflicts_with_all = ["show_tray", "toggle_tray", "quit_running", "once", "demo", "print_plist"])]
    hide_tray: bool,

    /// Tell the running instance to toggle its menu bar / tray icon and exit.
    #[arg(long, conflicts_with_all = ["show_tray", "hide_tray", "quit_running", "once", "demo", "print_plist"])]
    toggle_tray: bool,

    /// Ask the running instance to shut down cleanly and exit.
    #[arg(long, conflicts_with_all = ["show_tray", "hide_tray", "toggle_tray", "once", "demo", "print_plist"])]
    quit_running: bool,

    /// Read battery once, set the LED colour once, and exit without releasing
    /// `0x8071` control.
    #[arg(long, conflicts_with = "demo")]
    once: bool,

    /// Log battery readings and computed colours without writing to the LED.
    #[arg(long)]
    dry_run: bool,

    /// Sweep simulated battery states (100% -> 5%, charging, full) on the live
    /// device to preview the colour curve immediately.
    #[arg(long, conflicts_with = "once")]
    demo: bool,

    /// Delay between `--demo` steps, in milliseconds.
    #[arg(long, default_value_t = 1500, value_parser = clap::value_parser!(u64).range(100..))]
    demo_step_ms: u64,

    /// Print a macOS LaunchAgent plist for the given binary path and exit.
    #[arg(
        long,
        value_name = "BINARY_PATH",
        conflicts_with_all = ["once", "demo", "dry_run", "show_tray", "hide_tray", "toggle_tray", "quit_running"]
    )]
    print_plist: Option<String>,

    /// Write structured logs to this file with built-in size-based rotation
    /// instead of stderr.
    #[arg(long, value_name = "PATH")]
    log_file: Option<PathBuf>,

    /// Maximum size of each log file in KiB before rotating (`16`–`102400`).
    #[arg(long, value_parser = clap::value_parser!(u32).range(16..=102_400))]
    log_max_kb: Option<u32>,

    /// Number of rotated log backups to keep (`.1` .. `.N`, `0`–`20`).
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=20))]
    log_backups: Option<u8>,
}

impl Cli {
    /// Merge explicit CLI overrides on top of `base` loaded from `config.toml`.
    fn merge_into(&self, base: &AppConfig) -> AppConfig {
        let mut cfg = base.clone();
        if let Some(device) = &self.device {
            cfg.device = Some(device.clone());
        }
        if let Some(brightness) = self.brightness {
            cfg.brightness = brightness;
        }
        if let Some(charging) = self.charging {
            cfg.charging = charging;
        }
        if let Some(tray_display) = self.tray_display {
            cfg.tray_display = tray_display;
        }
        if let Some(fallback_secs) = self.fallback_secs {
            cfg.fallback_secs = fallback_secs;
        }
        if let Some(log_max_kb) = self.log_max_kb {
            cfg.log_max_kb = log_max_kb;
        }
        if let Some(log_backups) = self.log_backups {
            cfg.log_backups = log_backups;
        }
        cfg
    }

    fn remote_command(&self) -> Option<ControlCommand> {
        if self.show_tray {
            Some(ControlCommand::ShowTray)
        } else if self.hide_tray {
            Some(ControlCommand::HideTray)
        } else if self.toggle_tray {
            Some(ControlCommand::ToggleTray)
        } else if self.quit_running {
            Some(ControlCommand::Quit)
        } else {
            None
        }
    }
}

/// Tracks wall-clock vs monotonic-clock drift to detect host sleep/wake
/// without linking AppKit or Win32 power notifications.
struct HostWakeDetector {
    last_wall: SystemTime,
    last_mono: Instant,
}

impl HostWakeDetector {
    fn new() -> Self {
        Self {
            last_wall: SystemTime::now(),
            last_mono: Instant::now(),
        }
    }

    /// Returns `true` if the host wall clock jumped well ahead of the monotonic
    /// clock since the previous check (indicating system sleep/wake).
    fn check_woke(&mut self) -> bool {
        let now_wall = SystemTime::now();
        let now_mono = Instant::now();
        let wall_elapsed = now_wall
            .duration_since(self.last_wall)
            .unwrap_or(Duration::ZERO);
        let mono_elapsed = now_mono.saturating_duration_since(self.last_mono);
        self.last_wall = now_wall;
        self.last_mono = now_mono;
        wall_elapsed.saturating_sub(mono_elapsed) >= HOST_WAKE_DRIFT
    }
}

/// Active RGB lease and last applied colour for the currently attached device.
struct ActiveTarget {
    name: String,
    route: DeviceRoute,
    channel: WeakSharedChannel,
    lease: Option<RgbControlLease>,
    last_color: Option<Rgb>,
    last_battery: Option<BatteryInfo>,
}

impl ActiveTarget {
    /// Whether `shared` is the exact same open connection as before.
    fn same_connection(&self, route: &DeviceRoute, shared: &SharedChannel) -> bool {
        self.route == *route && self.channel == shared.downgrade()
    }

    async fn release_lease(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        let Some(shared) = self.channel.upgrade() else {
            debug!("channel already closed; no 0x8071 lease to release");
            return;
        };
        match release_rgb_control(&shared, lease, || true).await {
            Ok(()) => info!(device = %self.name, "released 0x8071 RGB control back to firmware"),
            Err(err) => warn!(device = %self.name, error = %err, "could not release RGB control"),
        }
    }
}

struct MatchedDevice {
    name: String,
    route: DeviceRoute,
    battery: Option<BatteryInfo>,
}

/// Outcome of a single [`reconcile`] pass (used by `--once` for retries and
/// exit status).
enum ReconcileOutcome {
    /// Colour was applied (or already up to date).
    Synced,
    /// Enumeration succeeded, but no matching online device was ready yet.
    NotReady(String),
    /// Enumeration or RGB write failed.
    Failed(String),
}

/// Runtime state shared across daemon reconciliation ticks.
struct DaemonState {
    config: AppConfig,
    config_file: PathBuf,
    stats_file: PathBuf,
    log_file: PathBuf,
    method: LightingMethod,
    dry_run: bool,
    active: Option<ActiveTarget>,
    last_known_name: Option<String>,
    eta: EtaTracker,
    tray: Option<TrayHandle>,
}

impl DaemonState {
    fn publish_tray(&self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let snapshot = match &self.active {
            Some(target) => {
                let eta_label = match &target.last_battery {
                    Some(bat) => self.eta.estimate(&target.name, bat).format_label(),
                    None => "Reading battery…".to_owned(),
                };
                // Keep the tray icon tint at full semantic saturation even if
                // the physical mouse LED is dimmed or turned off (`brightness = 0`).
                let icon_color = target
                    .last_battery
                    .as_ref()
                    .map(|bat| color_for_battery(bat, self.config.charging, 100))
                    .or(target.last_color);
                TraySnapshot {
                    device_name: Some(target.name.clone()),
                    online: true,
                    battery: target.last_battery.clone(),
                    color: icon_color,
                    eta_label,
                    config: self.config.clone(),
                    quit: false,
                }
            }
            None => TraySnapshot {
                device_name: self.last_known_name.clone(),
                online: false,
                battery: None,
                color: None,
                eta_label: if self.last_known_name.is_some() {
                    "Device asleep or offline".to_owned()
                } else {
                    "Waiting for device…".to_owned()
                },
                config: self.config.clone(),
                quit: false,
            },
        };
        tray.publish(snapshot);
    }

    fn save_config(&self) {
        if let Err(err) = self.config.save(&self.config_file) {
            warn!(error = %err, path = %self.config_file.display(), "failed to save config.toml");
        }
    }

    fn save_stats(&self) {
        if let Err(err) = self.eta.store().save(&self.stats_file) {
            warn!(error = %err, path = %self.stats_file.display(), "failed to save battery-stats.json");
        }
    }
}

/// Pick the target device from `inventories`.
///
/// When `query` is omitted (auto-detect), prefers an online device exposing
/// both RGB lighting and a battery reading. If `active_route` is still online
/// with RGB lighting but transiently reports `battery: None`, it is kept as
/// the fallback match so an active `0x8071` lease is not dropped mid-session.
fn find_target(
    inventories: &[DeviceInventory],
    query: Option<&str>,
    active_route: Option<&DeviceRoute>,
) -> Option<MatchedDevice> {
    let needle = query.map(str::to_lowercase);
    let mut fallback_named = None;
    let mut auto_candidate = None;
    let mut active_lighting_fallback = None;

    for inventory in inventories {
        for paired in inventory.paired.iter().filter(|p| p.online) {
            let Some(route) = DeviceRoute::for_slot(inventory, paired.slot) else {
                continue;
            };
            let name = paired
                .codename
                .clone()
                .unwrap_or_else(|| format!("Slot {}", paired.slot));
            let has_lighting = paired.capabilities.is_some_and(|c| c.lighting);

            if let Some(needle) = &needle {
                if name.to_lowercase().contains(needle) {
                    let matched = MatchedDevice {
                        name,
                        route,
                        battery: paired.battery.clone(),
                    };
                    if has_lighting {
                        return Some(matched);
                    }
                    fallback_named.get_or_insert(matched);
                }
            } else if has_lighting {
                let is_active = active_route.is_some_and(|active| *active == route);
                if paired.battery.is_some() {
                    let matched = MatchedDevice {
                        name,
                        route,
                        battery: paired.battery.clone(),
                    };
                    if is_active {
                        return Some(matched);
                    }
                    auto_candidate.get_or_insert(matched);
                } else if is_active {
                    active_lighting_fallback = Some(MatchedDevice {
                        name,
                        route,
                        battery: None,
                    });
                }
            }
        }
    }

    if needle.is_some() {
        fallback_named
    } else {
        active_lighting_fallback.or(auto_candidate)
    }
}

fn format_battery(info: &BatteryInfo) -> String {
    let charge = info
        .percentage
        .map_or_else(|| format!("{:?}", info.level), |pct| format!("{pct}%"));
    format!("{charge} ({:?}, {:?})", info.status, info.level)
}

async fn apply_rgb(
    shared: &SharedChannel,
    method: LightingMethod,
    color: Rgb,
    lease: &mut Option<RgbControlLease>,
) -> Result<()> {
    let new_lease = LightingWrite { method, color }
        .apply_on(shared, || false, || true)
        .await
        .with_context(|| format!("write RGB #{color}"))?;
    // Keep the first lease taken on this connection so release restores the
    // original pre-claim firmware flags.
    if let Some(new_lease) = new_lease {
        match lease {
            Some(existing) if new_lease.continues(existing) => {}
            _ => *lease = Some(new_lease),
        }
    }
    Ok(())
}

fn is_route_online(inventories: &[DeviceInventory], route: &DeviceRoute) -> bool {
    inventories.iter().any(|inventory| {
        inventory.paired.iter().any(|paired| {
            paired.online && DeviceRoute::for_slot(inventory, paired.slot).as_ref() == Some(route)
        })
    })
}

/// Reconcile inventory, update active-time ETA tracking, sync the LED colour,
/// and publish the latest snapshot to the tray UI.
async fn reconcile(
    enumerator: &mut openlogi_hid::Enumerator,
    registry: &ChannelRegistry,
    state: &mut DaemonState,
    force_write: bool,
    reason: &str,
) -> ReconcileOutcome {
    if force_write && let Some(target) = state.active.as_mut() {
        target.last_color = None;
    }

    let inventories = match enumerator.enumerate().await {
        Ok(inv) => inv,
        Err(err) => {
            warn!(reason, error = %err, "HID++ enumeration failed");
            return ReconcileOutcome::Failed(format!("HID++ enumeration failed: {err}"));
        }
    };

    if enumerator.open_failures_last_tick() && inventories.is_empty() {
        #[cfg(target_os = "macos")]
        if !openlogi_hid::permissions::has_access() {
            warn!(
                "HID++ device open failed and macOS Input Monitoring is not granted — \
                 if using Bluetooth or a keyboard, add this binary in System Settings -> Privacy & Security -> Input Monitoring"
            );
        } else {
            warn!(
                "HID++ device open failed — another app (such as Logitech G HUB or Logi Options+) may hold the device exclusively"
            );
        }
        #[cfg(not(target_os = "macos"))]
        warn!("HID++ device open failed — check HID device permissions or conflicting apps");
    }

    let now = Instant::now();
    let active_route = state.active.as_ref().map(|t| t.route.clone());
    let Some(matched) = find_target(
        &inventories,
        state.config.device.as_deref(),
        active_route.as_ref(),
    ) else {
        if let Some(mut prev) = state.active.take() {
            info!(device = %prev.name, reason, "target device offline or disconnected");
            state.eta.mark_offline(now);
            // Only attempt an over-the-wire lease release if the device itself is
            // still online. Behind a Lightspeed/Unifying receiver the receiver's
            // HID++ channel stays open after the mouse sleeps or powers off, so
            // attempting a write there would block for the 5s HID++ timeout.
            if is_route_online(&inventories, &prev.route) {
                prev.release_lease().await;
            }
            state.publish_tray();
        } else {
            debug!(reason, "target device not currently online");
        }
        return ReconcileOutcome::NotReady(match &state.config.device {
            Some(name) => format!("no online device matching `{name}` found"),
            None => "no online device with both battery and RGB lighting found".to_owned(),
        });
    };

    state.last_known_name = Some(matched.name.clone());

    let Some(shared) = registry.lookup(&matched.route) else {
        debug!(device = %matched.name, route = %matched.route, "no open channel in registry yet");
        return ReconcileOutcome::NotReady(format!("no open HID++ channel for {}", matched.name));
    };

    let Some(battery) = matched.battery else {
        debug!(device = %matched.name, "battery reading unavailable on this pass");
        return ReconcileOutcome::NotReady(format!(
            "battery reading unavailable for {}",
            matched.name
        ));
    };

    if state.eta.observe(&matched.name, &battery, now) {
        state.save_stats();
    }

    let color = color_for_battery(&battery, state.config.charging, state.config.brightness);

    let is_new_connection = state
        .active
        .as_ref()
        .is_none_or(|cur| !cur.same_connection(&matched.route, &shared));
    let color_changed = state
        .active
        .as_ref()
        .is_none_or(|cur| cur.last_color != Some(color));

    if is_new_connection {
        if let Some(mut prev) = state.active.take()
            && is_route_online(&inventories, &prev.route)
        {
            prev.release_lease().await;
        }
        state.active = Some(ActiveTarget {
            name: matched.name.clone(),
            route: matched.route.clone(),
            channel: shared.downgrade(),
            lease: None,
            last_color: None,
            last_battery: Some(battery.clone()),
        });
    } else if let Some(target) = state.active.as_mut() {
        target.last_battery = Some(battery.clone());
    }

    let should_write = is_new_connection || force_write || color_changed;
    if !should_write {
        debug!(
            device = %matched.name,
            reason,
            battery = %format_battery(&battery),
            color = %color,
            "unchanged; skipping RGB write"
        );
        state.publish_tray();
        return ReconcileOutcome::Synced;
    }

    info!(
        device = %matched.name,
        route = %matched.route,
        reason,
        battery = %format_battery(&battery),
        color = %format!("#{color}"),
        dry_run = state.dry_run,
        "updating RGB colour"
    );

    if let Some(target) = state.active.as_mut() {
        if state.dry_run {
            target.last_color = Some(color);
        } else if let Err(err) = apply_rgb(&shared, state.method, color, &mut target.lease).await {
            let err_msg = format!("RGB write failed for {}: {err}", target.name);
            warn!(device = %target.name, error = %err, "RGB write failed");
            // Keep last_color cleared so the next event/fallback retries.
            target.last_color = None;
            state.publish_tray();
            return ReconcileOutcome::Failed(err_msg);
        } else {
            target.last_color = Some(color);
        }
    }
    state.publish_tray();
    ReconcileOutcome::Synced
}

/// Apply the current config's brightness/charging colour immediately on the
/// active device (if online) without waiting for a full re-enumeration.
async fn apply_current_config_live(state: &mut DaemonState) {
    let Some(target) = state.active.as_mut() else {
        state.publish_tray();
        return;
    };
    let Some(battery) = target.last_battery.clone() else {
        state.publish_tray();
        return;
    };
    let color = color_for_battery(&battery, state.config.charging, state.config.brightness);
    if target.last_color == Some(color) {
        state.publish_tray();
        return;
    }
    if state.dry_run {
        target.last_color = Some(color);
        state.publish_tray();
        return;
    }
    if let Some(shared) = target.channel.upgrade() {
        info!(
            device = %target.name,
            reason = "settings-change",
            battery = %format_battery(&battery),
            color = %format!("#{color}"),
            "updating RGB colour"
        );
        match apply_rgb(&shared, state.method, color, &mut target.lease).await {
            Ok(()) => target.last_color = Some(color),
            Err(err) => {
                warn!(device = %target.name, error = %err, "RGB write failed after settings change");
                target.last_color = None;
            }
        }
    }
    state.publish_tray();
}

async fn run_once(
    enumerator: &mut openlogi_hid::Enumerator,
    registry: &ChannelRegistry,
    state: &mut DaemonState,
) -> Result<()> {
    let mut last_message = String::new();

    for attempt in 1..=ONCE_ATTEMPTS {
        match reconcile(enumerator, registry, state, true, "once").await {
            ReconcileOutcome::Synced => return Ok(()),
            ReconcileOutcome::NotReady(msg) => {
                last_message = msg;
                if attempt < ONCE_ATTEMPTS {
                    debug!(attempt, "retrying one-shot probe after short delay");
                    tokio::time::sleep(ONCE_RETRY_DELAY).await;
                }
            }
            ReconcileOutcome::Failed(msg) => bail!("{msg}"),
        }
    }

    bail!("{last_message}")
}

async fn run_demo(
    enumerator: &mut openlogi_hid::Enumerator,
    registry: &ChannelRegistry,
    cli: &Cli,
    config: &AppConfig,
    shutdown: &mut ShutdownSignal,
) -> Result<()> {
    let inventories = enumerator.enumerate().await.context("enumerate HID++")?;
    let matched = find_target(&inventories, config.device.as_deref(), None).ok_or_else(|| {
        match &config.device {
            Some(name) => anyhow!("no online device matching `{name}` found"),
            None => anyhow!("no online device with both battery and RGB lighting found"),
        }
    })?;
    let shared = registry
        .lookup(&matched.route)
        .ok_or_else(|| anyhow!("no open HID++ channel for {}", matched.name))?;

    let method: LightingMethod = cli.method.into();
    let mut lease: Option<RgbControlLease> = None;

    let steps = [
        (
            "100% discharging",
            BatteryInfo {
                percentage: Some(100),
                level: BatteryLevel::Full,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "75% discharging",
            BatteryInfo {
                percentage: Some(75),
                level: BatteryLevel::Good,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "55% discharging",
            BatteryInfo {
                percentage: Some(55),
                level: BatteryLevel::Good,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "35% discharging",
            BatteryInfo {
                percentage: Some(35),
                level: BatteryLevel::Low,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "25% discharging",
            BatteryInfo {
                percentage: Some(25),
                level: BatteryLevel::Low,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "15% discharging",
            BatteryInfo {
                percentage: Some(15),
                level: BatteryLevel::Low,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "5% critical",
            BatteryInfo {
                percentage: Some(5),
                level: BatteryLevel::Critical,
                status: BatteryStatus::Discharging,
            },
        ),
        (
            "charging (40%)",
            BatteryInfo {
                percentage: Some(40),
                level: BatteryLevel::Good,
                status: BatteryStatus::Charging,
            },
        ),
        (
            "full (100%)",
            BatteryInfo {
                percentage: Some(100),
                level: BatteryLevel::Full,
                status: BatteryStatus::Full,
            },
        ),
    ];

    info!(device = %matched.name, step_ms = cli.demo_step_ms, "starting battery RGB demo");
    let mut outcome = Ok(());
    for (label, reading) in steps {
        let color = color_for_battery(&reading, config.charging, config.brightness);
        println!("  [demo] {label:<18} -> #{color}");
        if !cli.dry_run
            && let Err(err) = apply_rgb(&shared, method, color, &mut lease).await
        {
            outcome = Err(err);
            break;
        }
        tokio::select! {
            biased;
            () = shutdown.wait() => {
                println!("demo interrupted");
                break;
            }
            () = tokio::time::sleep(Duration::from_millis(cli.demo_step_ms)) => {}
        }
    }

    if let Some(lease) = lease {
        match release_rgb_control(&shared, lease, || true).await {
            Ok(()) => info!(device = %matched.name, "released 0x8071 RGB control back to firmware"),
            Err(err) => {
                warn!(device = %matched.name, error = %err, "could not release RGB control");
            }
        }
    }
    outcome
}

/// Eagerly-registered `SIGINT`/`SIGTERM` listener so signals arriving during
/// startup, HID++ writes, or `reconcile` are buffered rather than lost.
struct ShutdownSignal {
    #[cfg(unix)]
    sigint: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    sigterm: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignal {
    fn new() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Self {
                sigint: signal(SignalKind::interrupt()).ok(),
                sigterm: signal(SignalKind::terminate()).ok(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    async fn wait(&mut self) {
        #[cfg(unix)]
        {
            let sigint = async {
                if let Some(s) = &mut self.sigint {
                    s.recv().await;
                } else {
                    let _ = tokio::signal::ctrl_c().await;
                }
            };
            let sigterm = async {
                if let Some(s) = &mut self.sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                () = sigint => {}
                () = sigterm => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

/// The CLI spelling of a `ValueEnum` variant (e.g. `perkeyv2`).
fn value_name(value: impl ValueEnum) -> String {
    value
        .to_possible_value()
        .map_or_else(String::new, |v| v.get_name().to_owned())
}

/// Escape text for an XML `<string>` element.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn stderr_log_path(log_path: &str) -> String {
    if let Some(stem) = log_path.strip_suffix(".log") {
        format!("{stem}-stderr.log")
    } else {
        format!("{log_path}.stderr")
    }
}

fn render_launchagent_plist(binary_path: &str, default_log: &str, cli: &Cli) -> String {
    let log_path = cli
        .log_file
        .as_deref()
        .map_or_else(|| default_log.to_owned(), |p| p.display().to_string());
    let stderr_path = stderr_log_path(&log_path);

    let mut args = vec![binary_path.to_owned()];
    if let Some(device) = &cli.device {
        args.push("--device".to_owned());
        args.push(device.clone());
    }
    if let Some(brightness) = cli.brightness {
        args.push("--brightness".to_owned());
        args.push(brightness.to_string());
    }
    if let Some(charging) = cli.charging {
        args.push("--charging".to_owned());
        args.push(value_name(charging));
    }
    if let Some(tray_display) = cli.tray_display {
        args.push("--tray-display".to_owned());
        args.push(value_name(tray_display));
    }
    if !matches!(cli.method, Method::Auto) {
        args.push("--method".to_owned());
        args.push(value_name(cli.method));
    }
    if let Some(fallback_secs) = cli.fallback_secs {
        args.push("--fallback-secs".to_owned());
        args.push(fallback_secs.to_string());
    }
    if cli.no_tray {
        args.push("--no-tray".to_owned());
    }
    args.push("--log-file".to_owned());
    args.push(log_path);
    if let Some(log_max_kb) = cli.log_max_kb {
        args.push("--log-max-kb".to_owned());
        args.push(log_max_kb.to_string());
    }
    if let Some(log_backups) = cli.log_backups {
        args.push("--log-backups".to_owned());
        args.push(log_backups.to_string());
    }

    let arg_lines: String = args
        .iter()
        .map(|arg| format!("        <string>{}</string>\n", xml_escape(arg)))
        .collect();
    let escaped_stderr = xml_escape(&stderr_path);
    let process_type = if cli.no_tray {
        "Background"
    } else {
        "Interactive"
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>local.logi-battery-rgb</string>
    <key>ProgramArguments</key>
    <array>
{arg_lines}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>{process_type}</string>
    <key>StandardOutPath</key>
    <string>{escaped_stderr}</string>
    <key>StandardErrorPath</key>
    <string>{escaped_stderr}</string>
</dict>
</plist>
"#
    )
}

/// Whether a HID++ event implies the device may have slept/reconnected and
/// therefore wiped its volatile RGB RAM.
const fn is_wake_or_reconnect(source: HidppEventSource) -> bool {
    matches!(
        source,
        HidppEventSource::ReceiverConnection | HidppEventSource::WirelessDeviceStatus
    )
}

/// Schedule or clear the bounded short repair retry based on the latest
/// enumerator pass.
fn update_repair_retry(
    enumerator: &openlogi_hid::Enumerator,
    repair_deadline: &mut Option<tokio::time::Instant>,
    repair_attempts: &mut u8,
) {
    if enumerator.retry_needed_last_tick() && *repair_attempts < MAX_REPAIR_RETRIES {
        *repair_deadline = Some(tokio::time::Instant::now() + REPAIR_RETRY_DELAY);
    } else {
        *repair_deadline = None;
        if !enumerator.retry_needed_last_tick() {
            *repair_attempts = 0;
        }
    }
}

/// Open a file in the host OS's default editor/viewer (zero external crates).
fn open_in_default_app(path: &Path) {
    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let res = std::process::Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(path)
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = std::process::Command::new("xdg-open").arg(path).spawn();

    if let Err(err) = res {
        warn!(path = %path.display(), error = %err, "failed to open file");
    }
}

/// Attach to parent console on Windows when invoked with CLI flags so `--help`,
/// `--demo`, `--once`, etc. print output in PowerShell/cmd while double-clicking
/// the `.exe` shows no console window.
#[cfg(target_os = "windows")]
fn attach_parent_console_if_cli() {
    if std::env::args_os().len() > 1 {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn attach_parent_console_if_cli() {}

fn init_logging(log_file: Option<&Path>, max_kb: u32, backups: u8) -> Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    if let Some(path) = log_file {
        let max_bytes = u64::from(max_kb) * 1024;
        let writer = RotatingFileWriter::open(path.to_path_buf(), max_bytes, usize::from(backups))
            .with_context(|| format!("open rotating log file {}", path.display()))?;
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_target(false)
            .with_ansi(false)
            .with_writer(writer)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_target(false)
            .init();
    }
    Ok(())
}

/// Core async daemon loop shared between tray mode and `--no-tray` headless mode.
async fn run_daemon(
    mut state: DaemonState,
    mut app_cmd_rx: mpsc::UnboundedReceiver<AppCommand>,
    mut ipc_cmd_rx: mpsc::UnboundedReceiver<ControlCommand>,
    _ipc_guard: Option<ipc::ServerGuard>,
) -> Result<()> {
    let mut shutdown = ShutdownSignal::new();

    let registry = ChannelRegistry::default();
    let (event_tx, mut event_rx) = event_channel();
    let mut enumerator = openlogi_hid::host::enumerator()
        .with_registry(registry.clone())
        .with_event_notifier(event_tx);

    let mut repair_deadline: Option<tokio::time::Instant> = None;
    let mut repair_attempts: u8 = 0;

    let _ = reconcile(&mut enumerator, &registry, &mut state, true, "startup").await;
    update_repair_retry(&enumerator, &mut repair_deadline, &mut repair_attempts);

    let mut hotplug = match openlogi_hid::watch_hotplug() {
        Ok(stream) => Some(stream),
        Err(err) => {
            warn!(error = %err, "OS hotplug watcher unavailable; relying on HID++ events and fallback timer");
            None
        }
    };

    let mut fallback_ticker =
        tokio::time::interval(Duration::from_secs(state.config.fallback_secs));
    fallback_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick (we already reconciled at startup).
    fallback_ticker.tick().await;

    let mut wake_detector = HostWakeDetector::new();

    info!(
        device = state.config.device.as_deref().unwrap_or("<auto>"),
        brightness = state.config.brightness,
        charging = ?state.config.charging,
        tray_display = ?state.config.tray_display,
        tray_visible = state.config.tray_visible,
        fallback_secs = state.config.fallback_secs,
        "listening for HID++ battery & wake events (Ctrl+C / SIGTERM to stop)"
    );

    loop {
        tokio::select! {
            biased;
            () = shutdown.wait() => {
                info!("shutting down");
                break;
            }
            Some(cmd) = app_cmd_rx.recv() => {
                match cmd {
                    AppCommand::SetDisplayMode(mode) => {
                        state.config.tray_display = mode;
                        state.save_config();
                        state.publish_tray();
                    }
                    AppCommand::SetBrightness(level) => {
                        state.config.brightness = level.min(100);
                        state.save_config();
                        apply_current_config_live(&mut state).await;
                    }
                    AppCommand::SetChargingMode(mode) => {
                        state.config.charging = mode;
                        state.save_config();
                        apply_current_config_live(&mut state).await;
                    }
                    AppCommand::SetTrayVisible(visible) => {
                        state.config.tray_visible = visible;
                        state.save_config();
                        state.publish_tray();
                    }
                    AppCommand::OpenLogFile => {
                        open_in_default_app(&state.log_file);
                    }
                    AppCommand::OpenConfigFile => {
                        if !state.config_file.exists() {
                            state.save_config();
                        }
                        open_in_default_app(&state.config_file);
                    }
                    AppCommand::Quit => {
                        info!("quit requested from tray menu");
                        break;
                    }
                }
            }
            Some(ctrl) = ipc_cmd_rx.recv() => {
                match ctrl {
                    ControlCommand::ShowTray => {
                        state.config.tray_visible = true;
                        state.save_config();
                        state.publish_tray();
                    }
                    ControlCommand::HideTray => {
                        state.config.tray_visible = false;
                        state.save_config();
                        state.publish_tray();
                    }
                    ControlCommand::ToggleTray => {
                        state.config.tray_visible = !state.config.tray_visible;
                        state.save_config();
                        state.publish_tray();
                    }
                    ControlCommand::Quit => {
                        info!("quit requested via local IPC");
                        break;
                    }
                }
            }
            Some(source) = event_rx.recv() => {
                // Reconcile on any HID++ notification: the event channel has
                // capacity 1, so reconciling even on a setting broadcast avoids
                // dropping a battery/wake event coalesced behind it.
                let wake = wake_detector.check_woke() || is_wake_or_reconnect(source);
                if wake {
                    tokio::time::sleep(WAKE_SETTLE).await;
                }
                // Drain any coalesced burst that arrived during settle.
                let mut saw_wake = wake;
                while let Ok(extra) = event_rx.try_recv() {
                    if is_wake_or_reconnect(extra) {
                        saw_wake = true;
                    }
                }
                repair_attempts = 0;
                let _ = reconcile(
                    &mut enumerator,
                    &registry,
                    &mut state,
                    saw_wake,
                    if saw_wake { "hidpp-wake" } else { "hidpp-event" },
                ).await;
                update_repair_retry(&enumerator, &mut repair_deadline, &mut repair_attempts);
            }
            event = async {
                match &mut hotplug {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => match event {
                Some(event) => {
                    debug!(?event, "OS HID hotplug event");
                    tokio::time::sleep(HOTPLUG_SETTLE).await;
                    let _ = wake_detector.check_woke();
                    repair_attempts = 0;
                    let _ = reconcile(&mut enumerator, &registry, &mut state, true, "hotplug").await;
                    update_repair_retry(&enumerator, &mut repair_deadline, &mut repair_attempts);
                }
                None => {
                    warn!("OS HID hotplug stream ended; relying on HID++ events and fallback timer");
                    hotplug = None;
                }
            },
            () = async {
                match repair_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                repair_deadline = None;
                repair_attempts = repair_attempts.saturating_add(1);
                let woke = wake_detector.check_woke();
                let _ = reconcile(&mut enumerator, &registry, &mut state, woke, "repair-retry").await;
                update_repair_retry(&enumerator, &mut repair_deadline, &mut repair_attempts);
            }
            _ = fallback_ticker.tick() => {
                let woke = wake_detector.check_woke();
                repair_attempts = 0;
                let _ = reconcile(
                    &mut enumerator,
                    &registry,
                    &mut state,
                    woke,
                    if woke { "host-wake" } else { "fallback" },
                ).await;
                update_repair_retry(&enumerator, &mut repair_deadline, &mut repair_attempts);
            }
        }
    }

    if let Some(mut target) = state.active.take() {
        target.release_lease().await;
    }
    state.save_stats();
    if let Some(tray) = &state.tray {
        tray.request_quit();
    }
    Ok(())
}

fn main() -> Result<()> {
    attach_parent_console_if_cli();
    let cli = Cli::parse();

    if let Some(binary_path) = &cli.print_plist {
        print!(
            "{}",
            render_launchagent_plist(
                binary_path,
                &config::default_log_path().display().to_string(),
                &cli
            )
        );
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("create Tokio runtime")?;

    // Handle remote control commands (`--show-tray`, `--hide-tray`, etc.).
    if let Some(cmd) = cli.remote_command() {
        let delivered = rt.block_on(ipc::send_command(cmd))?;
        if delivered {
            return Ok(());
        }
        bail!("no running logi-battery-rgb instance found");
    }

    let cfg_path = config::config_path();
    let stats_path = config::stats_path();
    let base_config = AppConfig::load(&cfg_path).unwrap_or_else(|err| {
        eprintln!(
            "warning: failed to load {}: {err:#}; using defaults",
            cfg_path.display()
        );
        AppConfig::default()
    });
    let app_config = cli.merge_into(&base_config);

    // Single-instance check for normal tray launches: if already running,
    // ask the existing instance to unhide its tray icon and exit cleanly.
    let tray_mode = !cli.once && !cli.demo && !cli.no_tray;
    if tray_mode
        && rt
            .block_on(ipc::send_command(ControlCommand::ShowTray))
            .unwrap_or(false)
    {
        return Ok(());
    }

    // Use rotating file logging when `--log-file` is passed, or automatically
    // when launched non-interactively (macOS .app / LaunchAgent / Windows GUI).
    let effective_log_file = if let Some(path) = &cli.log_file {
        Some(path.clone())
    } else if tray_mode && !std::io::stderr().is_terminal() {
        Some(config::default_log_path())
    } else {
        None
    };
    init_logging(
        effective_log_file.as_deref(),
        app_config.log_max_kb,
        app_config.log_backups,
    )?;

    let log_file_for_menu = effective_log_file.unwrap_or_else(config::default_log_path);

    // One-shot / demo modes run directly on Tokio without a tray loop.
    if cli.demo {
        return rt.block_on(async {
            let mut shutdown = ShutdownSignal::new();
            let registry = ChannelRegistry::default();
            let (event_tx, _event_rx) = event_channel();
            let mut enumerator = openlogi_hid::host::enumerator()
                .with_registry(registry.clone())
                .with_event_notifier(event_tx);
            run_demo(&mut enumerator, &registry, &cli, &app_config, &mut shutdown).await
        });
    }

    if cli.once {
        let mut state = DaemonState {
            config: app_config,
            config_file: cfg_path,
            stats_file: stats_path.clone(),
            log_file: log_file_for_menu,
            method: cli.method.into(),
            dry_run: cli.dry_run,
            active: None,
            last_known_name: None,
            eta: EtaTracker::new(StatsStore::load(&stats_path)),
            tray: None,
        };
        return rt.block_on(async {
            let registry = ChannelRegistry::default();
            let (event_tx, _event_rx) = event_channel();
            let mut enumerator = openlogi_hid::host::enumerator()
                .with_registry(registry.clone())
                .with_event_notifier(event_tx);
            run_once(&mut enumerator, &registry, &mut state).await
        });
    }

    let (app_cmd_tx, app_cmd_rx) = mpsc::unbounded_channel();
    let (ipc_cmd_tx, ipc_cmd_rx) = mpsc::unbounded_channel();
    let ipc_guard = rt.block_on(async {
        match ipc::start_server(ipc_cmd_tx) {
            Ok(guard) => Some(guard),
            Err(err) => {
                warn!(error = %err, "local IPC control server unavailable");
                None
            }
        }
    });

    // Headless daemon mode (`--no-tray`).
    if cli.no_tray {
        let state = DaemonState {
            config: app_config,
            config_file: cfg_path,
            stats_file: stats_path.clone(),
            log_file: log_file_for_menu,
            method: cli.method.into(),
            dry_run: cli.dry_run,
            active: None,
            last_known_name: None,
            eta: EtaTracker::new(StatsStore::load(&stats_path)),
            tray: None,
        };
        return rt.block_on(run_daemon(state, app_cmd_rx, ipc_cmd_rx, ipc_guard));
    }

    // Native tray mode: main thread runs the OS event loop; background thread
    // drives Tokio + HID++ + IPC.
    let initial_snapshot = TraySnapshot::initial(app_config.clone());
    let method: LightingMethod = cli.method.into();
    let dry_run = cli.dry_run;
    let mut worker_handle: Option<std::thread::JoinHandle<()>> = None;

    tray::run_event_loop(initial_snapshot, app_cmd_tx, |tray_handle| {
        let state = DaemonState {
            config: app_config,
            config_file: cfg_path,
            stats_file: stats_path.clone(),
            log_file: log_file_for_menu,
            method,
            dry_run,
            active: None,
            last_known_name: None,
            eta: EtaTracker::new(StatsStore::load(&stats_path)),
            tray: Some(tray_handle),
        };
        let handle = std::thread::Builder::new()
            .name("hidpp-daemon".to_owned())
            .spawn(move || {
                if let Err(err) = rt.block_on(run_daemon(state, app_cmd_rx, ipc_cmd_rx, ipc_guard))
                {
                    tracing::error!(error = %err, "daemon exited with error");
                }
            });
        match handle {
            Ok(join) => worker_handle = Some(join),
            Err(err) => tracing::error!(error = %err, "failed to spawn daemon thread"),
        }
    })?;

    if let Some(join) = worker_handle {
        let _ = join.join();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use openlogi_core::device::{
        BatteryInfo, BatteryLevel, BatteryStatus, Capabilities, DeviceInventory, DeviceKind,
        PairedDevice, ReceiverInfo,
    };
    use openlogi_hid::DeviceRoute;

    use super::{Cli, find_target, render_launchagent_plist};

    fn sample_inventory(battery: Option<BatteryInfo>) -> (DeviceInventory, DeviceRoute) {
        let inventory = DeviceInventory {
            receiver: ReceiverInfo {
                vendor_id: 0x046d,
                product_id: 0xc547,
                name: "Lightspeed Receiver".into(),
                unique_id: Some("A64CFBD7".into()),
            },
            paired: vec![PairedDevice {
                slot: 1,
                kind: DeviceKind::Mouse,
                codename: Some("G305 X SUPERLIGHT".into()),
                wpid: Some(0x40bb),
                online: true,
                battery,
                model_info: None,
                capabilities: Some(Capabilities {
                    lighting: true,
                    ..Capabilities::default()
                }),
                hidpp10: false,
                settings_revision: 0,
            }],
        };
        let route = DeviceRoute::for_slot(&inventory, 1).expect("receiver slot route");
        (inventory, route)
    }

    #[test]
    fn plist_forwards_explicit_overrides_and_escapes_args_and_log_path() {
        let cli = Cli::parse_from([
            "logi-battery-rgb",
            "--device",
            "a&b<c>",
            "--method",
            "perkeyv2",
            "--tray-display",
            "icon-only",
            "--log-max-kb",
            "512",
            "--log-backups",
            "4",
        ]);
        let plist = render_launchagent_plist("/bin/x", "/Users/a&b/Library/Logs/app.log", &cli);
        assert!(plist.contains("<string>a&amp;b&lt;c&gt;</string>"));
        assert!(plist.contains("<string>--method</string>\n        <string>perkeyv2</string>"));
        assert!(
            plist.contains("<string>--tray-display</string>\n        <string>icon-only</string>")
        );
        assert!(plist.contains(
            "<string>--log-file</string>\n        <string>/Users/a&amp;b/Library/Logs/app.log</string>"
        ));
        assert!(plist.contains("<string>--log-max-kb</string>\n        <string>512</string>"));
        assert!(plist.contains("<string>--log-backups</string>\n        <string>4</string>"));
        assert!(plist.contains("<string>/Users/a&amp;b/Library/Logs/app-stderr.log</string>"));
    }

    #[test]
    fn plist_with_no_overrides_defers_preferences_to_config_toml() {
        let cli = Cli::parse_from(["logi-battery-rgb", "--print-plist", "/bin/x"]);
        let plist = render_launchagent_plist("/bin/x", "/Users/u/Library/Logs/app.log", &cli);
        assert!(!plist.contains("--brightness"));
        assert!(!plist.contains("--charging"));
        assert!(!plist.contains("--tray-display"));
        assert!(plist.contains("<string>--log-file</string>"));
        assert!(plist.contains("<key>SuccessfulExit</key>\n        <false/>"));
        assert!(plist.contains("<string>Interactive</string>"));

        let cli_headless =
            Cli::parse_from(["logi-battery-rgb", "--print-plist", "/bin/x", "--no-tray"]);
        let plist_headless =
            render_launchagent_plist("/bin/x", "/Users/u/Library/Logs/app.log", &cli_headless);
        assert!(plist_headless.contains("<string>--no-tray</string>"));
        assert!(plist_headless.contains("<string>Background</string>"));
    }

    #[test]
    fn print_plist_rejects_incompatible_mode_flags() {
        assert!(
            Cli::try_parse_from(["logi-battery-rgb", "--print-plist", "/bin/x", "--once"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["logi-battery-rgb", "--print-plist", "/bin/x", "--demo"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["logi-battery-rgb", "--print-plist", "/bin/x", "--dry-run"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["logi-battery-rgb", "--print-plist", "/bin/x", "--show-tray"])
                .is_err()
        );
    }

    #[test]
    fn auto_detect_keeps_active_lighting_device_on_transient_missing_battery() {
        let (inv_without_battery, route) = sample_inventory(None);
        assert!(find_target(std::slice::from_ref(&inv_without_battery), None, None).is_none());
        let kept = find_target(&[inv_without_battery], None, Some(&route))
            .expect("active lighting route should be retained");
        assert_eq!(kept.route, route);
        assert!(kept.battery.is_none());

        let (inv_with_battery, _) = sample_inventory(Some(BatteryInfo {
            percentage: Some(58),
            level: BatteryLevel::Good,
            status: BatteryStatus::Discharging,
        }));
        let found = find_target(&[inv_with_battery], None, None).expect("device with battery");
        assert_eq!(found.route, route);
        assert_eq!(found.battery.and_then(|b| b.percentage), Some(58));
    }

    #[test]
    fn auto_detect_does_not_switch_to_second_device_on_transient_missing_battery() {
        let (mut inv, active_route) = sample_inventory(None);
        inv.paired.push(PairedDevice {
            slot: 2,
            kind: DeviceKind::Keyboard,
            codename: Some("G915 TKL".into()),
            wpid: Some(0x407c),
            online: true,
            battery: Some(BatteryInfo {
                percentage: Some(90),
                level: BatteryLevel::Full,
                status: BatteryStatus::Discharging,
            }),
            model_info: None,
            capabilities: Some(Capabilities {
                lighting: true,
                ..Capabilities::default()
            }),
            hidpp10: false,
            settings_revision: 0,
        });
        let kept = find_target(&[inv], None, Some(&active_route))
            .expect("active device should not be preempted by second device");
        assert_eq!(kept.route, active_route);
        assert!(kept.battery.is_none());
    }
}
