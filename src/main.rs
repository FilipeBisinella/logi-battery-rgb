//! Minimal standalone event-driven daemon that maps a Logitech HID++ RGB
//! device's battery level to its LED colour.
//!
//! Architecture:
//! - Uses `openlogi-hid` ONLY (IOKit HID + HID++ 2.0) — no GUI, no network,
//!   no Accessibility tap, no Camera, no G HUB, no OpenLogi agent.
//! - Primary path is **event-driven**: subscribes to HID++ push broadcasts
//!   (`0x1004` UnifiedBattery / `0x1000` BatteryStatus, `0x1D4B`
//!   WirelessDeviceStatus, and receiver `0x41` connection events) plus OS
//!   USB/Bluetooth hotplug, so idle CPU and radio traffic are effectively zero.
//! - On wake-from-sleep, reconnect, or macOS host resume, always re-applies
//!   the battery colour immediately because deep sleep clears volatile RGB RAM.
//! - A slow safety-net timer (default 10 minutes) catches any missed wireless
//!   packet.
//! - On `SIGINT` / `SIGTERM`, cleanly hands any `0x8071` RGB software-control
//!   lease back to firmware.

mod color;

use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow};
use clap::{Parser, ValueEnum};
use futures_lite::StreamExt as _;
use openlogi_core::color::Rgb;
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus, DeviceInventory};
use openlogi_hid::inventory::events::{HidppEventSource, event_channel};
use openlogi_hid::write::{LightingWrite, RgbControlLease, release_rgb_control};
use openlogi_hid::{ChannelRegistry, DeviceRoute, LightingMethod, SharedChannel, WeakSharedChannel};
use tracing::{debug, info, warn};

use color::{ChargingMode, color_for_battery};

/// Brief settle after a mouse radio wake before sending an RGB write.
const WAKE_SETTLE: Duration = Duration::from_millis(150);
/// Brief settle after OS USB/Bluetooth hotplug before re-enumerating.
const HOTPLUG_SETTLE: Duration = Duration::from_millis(400);
/// Wall-vs-monotonic clock drift threshold indicating the Mac slept and woke.
const HOST_WAKE_DRIFT: Duration = Duration::from_secs(10);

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
    about = "Event-driven standalone daemon that maps a Logitech HID++ RGB device's battery level to its LED colour."
)]
struct Cli {
    /// Optional case-insensitive substring of the device name to target (e.g. `g305`).
    /// When omitted, automatically selects the first online device exposing both
    /// battery and RGB lighting capabilities.
    #[arg(long, value_name = "NAME")]
    device: Option<String>,

    /// Safety-net fallback check interval in seconds (primary updates are push-driven).
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(5..))]
    fallback_secs: u64,

    /// LED brightness percentage (`0`–`100`).
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u8).range(0..=100))]
    brightness: u8,

    /// How the LED behaves while charging.
    #[arg(long, value_enum, default_value_t = ChargingMode::Battery)]
    charging: ChargingMode,

    /// Which HID++ lighting path to drive.
    #[arg(long, value_enum, default_value_t = Method::Auto)]
    method: Method,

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
    #[arg(long, value_name = "BINARY_PATH")]
    print_plist: Option<String>,
}

/// Tracks wall-clock vs monotonic-clock drift to detect macOS sleep/wake
/// without linking AppKit.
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

fn find_target(inventories: &[DeviceInventory], query: Option<&str>) -> Option<MatchedDevice> {
    let needle = query.map(str::to_lowercase);
    let mut fallback_named = None;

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
            } else if has_lighting && paired.battery.is_some() {
                return Some(MatchedDevice {
                    name,
                    route,
                    battery: paired.battery.clone(),
                });
            }
        }
    }

    fallback_named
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

/// Reconcile inventory and sync the LED colour. When `force_write` is `true`
/// (e.g., first attach, mouse wake from sleep, transport switch, or macOS wake),
/// writes the RGB colour even if the battery percentage didn't change, because
/// mouse deep sleep wipes volatile RAM.
async fn reconcile(
    enumerator: &mut openlogi_hid::Enumerator,
    registry: &ChannelRegistry,
    cli: &Cli,
    active: &mut Option<ActiveTarget>,
    force_write: bool,
    reason: &str,
) {
    let inventories = match enumerator.enumerate().await {
        Ok(inv) => inv,
        Err(err) => {
            warn!(reason, error = %err, "HID++ enumeration failed");
            return;
        }
    };

    if enumerator.open_failures_last_tick() && inventories.is_empty() {
        warn!(
            "HID++ device open failed — ensure this binary has macOS Input Monitoring permission"
        );
    }

    let Some(matched) = find_target(&inventories, cli.device.as_deref()) else {
        if let Some(prev) = active.take() {
            info!(device = %prev.name, reason, "target device offline or disconnected");
        } else {
            debug!(reason, "target device not currently online");
        }
        return;
    };

    let Some(shared) = registry.lookup(&matched.route) else {
        debug!(device = %matched.name, route = %matched.route, "no open channel in registry yet");
        return;
    };

    let Some(battery) = matched.battery else {
        debug!(device = %matched.name, "battery reading unavailable on this pass");
        return;
    };

    let color = color_for_battery(&battery, cli.charging, cli.brightness);
    let method: LightingMethod = cli.method.into();

    let is_new_connection = active
        .as_ref()
        .is_none_or(|cur| !cur.same_connection(&matched.route, &shared));
    let color_changed = active
        .as_ref()
        .is_none_or(|cur| cur.last_color != Some(color));

    if is_new_connection {
        if let Some(mut prev) = active.take() {
            prev.release_lease().await;
        }
        *active = Some(ActiveTarget {
            name: matched.name.clone(),
            route: matched.route.clone(),
            channel: shared.downgrade(),
            lease: None,
            last_color: None,
        });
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
        return;
    }

    info!(
        device = %matched.name,
        route = %matched.route,
        reason,
        battery = %format_battery(&battery),
        color = %format!("#{color}"),
        dry_run = cli.dry_run,
        "updating RGB colour"
    );

    if let Some(target) = active.as_mut() {
        if cli.dry_run {
            target.last_color = Some(color);
        } else if let Err(err) = apply_rgb(&shared, method, color, &mut target.lease).await {
            warn!(device = %target.name, error = %err, "RGB write failed");
            // Keep last_color cleared so the next event/fallback retries.
            target.last_color = None;
        } else {
            target.last_color = Some(color);
        }
    }
}

async fn run_demo(
    enumerator: &mut openlogi_hid::Enumerator,
    registry: &ChannelRegistry,
    cli: &Cli,
) -> Result<()> {
    let inventories = enumerator.enumerate().await.context("enumerate HID++")?;
    let matched = find_target(&inventories, cli.device.as_deref()).ok_or_else(|| {
        match &cli.device {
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
    for (label, reading) in steps {
        let color = color_for_battery(&reading, cli.charging, cli.brightness);
        println!("  [demo] {label:<18} -> #{color}");
        if !cli.dry_run {
            apply_rgb(&shared, method, color, &mut lease).await?;
        }
        tokio::select! {
            _ = shutdown_signal() => {
                println!("demo interrupted");
                break;
            }
            () = tokio::time::sleep(Duration::from_millis(cli.demo_step_ms)) => {}
        }
    }

    if let Some(lease) = lease {
        let _ = release_rgb_control(&shared, lease, || true).await;
        info!("released 0x8071 RGB control back to firmware");
    }
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(s) = &mut sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn render_launchagent_plist(binary_path: &str, cli: &Cli) -> String {
    let mut args = vec![binary_path.to_owned()];
    if let Some(device) = &cli.device {
        args.push("--device".to_owned());
        args.push(device.clone());
    }
    args.push("--brightness".to_owned());
    args.push(cli.brightness.to_string());
    args.push("--charging".to_owned());
    args.push(match cli.charging {
        ChargingMode::Battery => "battery".to_owned(),
        ChargingMode::Cyan => "cyan".to_owned(),
    });
    args.push("--fallback-secs".to_owned());
    args.push(cli.fallback_secs.to_string());

    let arg_lines: String = args
        .iter()
        .map(|arg| format!("        <string>{arg}</string>\n"))
        .collect();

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
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
    <key>StandardOutPath</key>
    <string>/tmp/logi-battery-rgb.log</string>
    <key>StandardErrorPath</key>
    <string>/tmp/logi-battery-rgb.log</string>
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

/// Whether a HID++ event is relevant to battery-driven RGB.
const fn is_relevant_event(source: HidppEventSource) -> bool {
    matches!(
        source,
        HidppEventSource::ReceiverConnection
            | HidppEventSource::WirelessDeviceStatus
            | HidppEventSource::UnifiedBattery
            | HidppEventSource::BatteryStatus
            | HidppEventSource::BatteryVoltage
            | HidppEventSource::AdcMeasurement
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Some(binary_path) = &cli.print_plist {
        print!("{}", render_launchagent_plist(binary_path, &cli));
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    #[cfg(target_os = "macos")]
    if !openlogi_hid::permissions::has_access() {
        warn!(
            "macOS Input Monitoring is not granted to this process; \
             if no devices appear, add this binary in System Settings -> Privacy & Security -> Input Monitoring"
        );
    }

    let registry = ChannelRegistry::default();
    let (event_tx, mut event_rx) = event_channel();
    let mut enumerator = openlogi_hid::host::enumerator()
        .with_registry(registry.clone())
        .with_event_notifier(event_tx);

    if cli.demo {
        return run_demo(&mut enumerator, &registry, &cli).await;
    }

    let mut active: Option<ActiveTarget> = None;
    reconcile(&mut enumerator, &registry, &cli, &mut active, true, "startup").await;

    if cli.once {
        return Ok(());
    }

    let mut hotplug = match openlogi_hid::watch_hotplug() {
        Ok(stream) => Some(stream),
        Err(err) => {
            warn!(error = %err, "OS hotplug watcher unavailable; relying on HID++ events and fallback timer");
            None
        }
    };

    let mut fallback_ticker = tokio::time::interval(Duration::from_secs(cli.fallback_secs));
    fallback_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick (we already reconciled at startup).
    fallback_ticker.tick().await;

    let mut wake_detector = HostWakeDetector::new();

    info!(
        device = cli.device.as_deref().unwrap_or("<auto>"),
        brightness = cli.brightness,
        charging = ?cli.charging,
        fallback_secs = cli.fallback_secs,
        "listening for HID++ battery & wake events (Ctrl+C / SIGTERM to stop)"
    );

    loop {
        tokio::select! {
            () = shutdown_signal() => {
                info!("shutting down");
                break;
            }
            Some(source) = event_rx.recv() => {
                if !is_relevant_event(source) {
                    debug!(?source, "ignoring unrelated HID++ event");
                    continue;
                }
                let wake = is_wake_or_reconnect(source) || wake_detector.check_woke();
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
                reconcile(
                    &mut enumerator,
                    &registry,
                    &cli,
                    &mut active,
                    saw_wake,
                    if saw_wake { "hidpp-wake" } else { "hidpp-battery" },
                ).await;
            }
            Some(event) = async {
                match &mut hotplug {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                debug!(?event, "OS HID hotplug event");
                tokio::time::sleep(HOTPLUG_SETTLE).await;
                let _ = wake_detector.check_woke();
                reconcile(&mut enumerator, &registry, &cli, &mut active, true, "hotplug").await;
            }
            () = registry.dead_channel_reported() => {
                debug!("dead HID++ channel reported; reconciling");
                reconcile(&mut enumerator, &registry, &cli, &mut active, true, "dead-channel").await;
            }
            _ = fallback_ticker.tick() => {
                let woke = wake_detector.check_woke();
                reconcile(
                    &mut enumerator,
                    &registry,
                    &cli,
                    &mut active,
                    woke,
                    if woke { "host-wake" } else { "fallback" },
                ).await;
            }
        }
    }

    if let Some(mut target) = active {
        target.release_lease().await;
    }
    Ok(())
}
