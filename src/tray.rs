//! Cross-platform native menu bar (macOS) and system tray (Windows) UI.
//!
//! Uses `tray-icon` + `muda` directly over native AppKit (`NSApplication`) on
//! macOS and Win32 (`GetMessageW`) on Windows — no webview, no `winit`, no
//! Dock icon. All UI mutations happen on the OS main thread.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use openlogi_core::color::Rgb;
use openlogi_core::device::{BatteryInfo, BatteryStatus};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::color::ChargingMode;
use crate::config::{AppConfig, TrayDisplayMode};
use crate::icon::render_battery_icon;

/// Snapshot pushed from the background HID++ worker to the tray UI.
#[derive(Debug, Clone)]
pub struct TraySnapshot {
    pub device_name: Option<String>,
    pub online: bool,
    pub battery: Option<BatteryInfo>,
    pub color: Option<Rgb>,
    pub eta_label: String,
    pub config: AppConfig,
    pub launch_at_login: bool,
    pub launch_at_login_supported: bool,
    pub quit: bool,
}

impl TraySnapshot {
    #[must_use]
    pub fn initial(
        config: AppConfig,
        launch_at_login: bool,
        launch_at_login_supported: bool,
    ) -> Self {
        Self {
            device_name: None,
            online: false,
            battery: None,
            color: None,
            eta_label: "Waiting for device…".to_owned(),
            config,
            launch_at_login,
            launch_at_login_supported,
            quit: false,
        }
    }
}

/// User actions triggered from the tray dropdown menu (or macOS `.app` reopen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCommand {
    SetDisplayMode(TrayDisplayMode),
    SetBrightness(u8),
    SetChargingMode(ChargingMode),
    ToggleLaunchAtLogin,
    SetTrayVisible(bool),
    OpenLogFile,
    OpenConfigFile,
    Quit,
}

/// Handle used by the background Tokio runtime to update or terminate the tray.
#[derive(Clone)]
pub struct TrayHandle {
    shared: Arc<Mutex<TraySnapshot>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl TrayHandle {
    /// Publish a new snapshot and wake the main-thread UI loop immediately.
    pub fn publish(&self, snapshot: TraySnapshot) {
        *self.shared.lock().unwrap_or_else(PoisonError::into_inner) = snapshot;
        (self.wake)();
    }

    /// Ask the main-thread UI loop to exit cleanly.
    pub fn request_quit(&self) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.quit = true;
        }
        (self.wake)();
    }
}

const BRIGHTNESS_LEVELS: [u8; 6] = [100, 80, 60, 40, 20, 0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IconCacheKey {
    pct: Option<u8>,
    color: Option<Rgb>,
    charging: bool,
    online: bool,
    display: TrayDisplayMode,
}

/// Live handles to the tray icon and dynamic menu items (owned on the main thread).
struct TrayUi {
    tray: TrayIcon,
    status_item: MenuItem,
    eta_item: MenuItem,
    #[cfg(target_os = "macos")]
    display_icon_pct: CheckMenuItem,
    #[cfg(target_os = "macos")]
    display_icon_only: CheckMenuItem,
    #[cfg(target_os = "macos")]
    display_text_only: CheckMenuItem,
    brightness_items: Vec<(u8, CheckMenuItem)>,
    charging_battery: CheckMenuItem,
    charging_cyan: CheckMenuItem,
    launch_at_login_item: CheckMenuItem,
    /// Track last rendered icon inputs so we don't reallocate icons unnecessarily.
    last_icon_key: Option<IconCacheKey>,
    last_visible: Option<bool>,
}

impl TrayUi {
    fn build(cmd_tx: mpsc::UnboundedSender<AppCommand>, initial: &TraySnapshot) -> Result<Self> {
        let menu = Menu::new();

        let status_item = MenuItem::new("Searching for Logitech device…", false, None);
        let eta_item = MenuItem::new(&initial.eta_label, false, None);
        menu.append(&status_item)?;
        menu.append(&eta_item)?;
        menu.append(&PredefinedMenuItem::separator())?;

        // Menu Bar Display submenu (macOS NSStatusItem supports icon+title, icon, or title;
        // Windows notification area displays an icon + hover tooltip).
        let id_disp_both = MenuId::new("display_icon_pct");
        let id_disp_icon = MenuId::new("display_icon_only");
        let id_disp_text = MenuId::new("display_text_only");
        #[cfg(target_os = "macos")]
        let (display_icon_pct, display_icon_only, display_text_only) = {
            let display_sub = Submenu::new("Menu Bar Display", true);
            let display_icon_pct = CheckMenuItem::with_id(
                id_disp_both.clone(),
                "Icon + Percentage",
                true,
                initial.config.tray_display == TrayDisplayMode::IconAndPercent,
                None,
            );
            let display_icon_only = CheckMenuItem::with_id(
                id_disp_icon.clone(),
                "Icon Only",
                true,
                initial.config.tray_display == TrayDisplayMode::IconOnly,
                None,
            );
            let display_text_only = CheckMenuItem::with_id(
                id_disp_text.clone(),
                "Text Only",
                true,
                initial.config.tray_display == TrayDisplayMode::TextOnly,
                None,
            );
            display_sub.append(&display_icon_pct)?;
            display_sub.append(&display_icon_only)?;
            display_sub.append(&display_text_only)?;
            menu.append(&display_sub)?;
            (display_icon_pct, display_icon_only, display_text_only)
        };

        // Brightness submenu.
        let bright_sub = Submenu::new("LED Brightness", true);
        let mut brightness_items = Vec::with_capacity(BRIGHTNESS_LEVELS.len());
        let mut bright_ids = Vec::with_capacity(BRIGHTNESS_LEVELS.len());
        for level in BRIGHTNESS_LEVELS {
            let id = MenuId::new(format!("bright_{level}"));
            let label = if level == 0 {
                "Off (0%)".to_owned()
            } else {
                format!("{level}%")
            };
            let item = CheckMenuItem::with_id(
                id.clone(),
                label,
                true,
                initial.config.brightness == level,
                None,
            );
            bright_sub.append(&item)?;
            brightness_items.push((level, item));
            bright_ids.push((id, level));
        }
        menu.append(&bright_sub)?;

        // While Charging submenu.
        let charge_sub = Submenu::new("While Charging", true);
        let id_charge_bat = MenuId::new("charge_battery");
        let id_charge_cyan = MenuId::new("charge_cyan");
        let charging_battery = CheckMenuItem::with_id(
            id_charge_bat.clone(),
            "Battery Gradient",
            true,
            initial.config.charging == ChargingMode::Battery,
            None,
        );
        let charging_cyan = CheckMenuItem::with_id(
            id_charge_cyan.clone(),
            "Cyan (#00b4ff)",
            true,
            initial.config.charging == ChargingMode::Cyan,
            None,
        );
        charge_sub.append(&charging_battery)?;
        charge_sub.append(&charging_cyan)?;
        menu.append(&charge_sub)?;

        menu.append(&PredefinedMenuItem::separator())?;

        let id_launch_login = MenuId::new("launch_at_login");
        let id_open_log = MenuId::new("open_log");
        let id_open_cfg = MenuId::new("open_config");
        let id_hide = MenuId::new("hide_tray");
        let id_quit = MenuId::new("quit");

        let login_label = if initial.launch_at_login_supported {
            "Launch at Login"
        } else {
            "Launch at Login (open .app)"
        };
        let launch_at_login_item = CheckMenuItem::with_id(
            id_launch_login.clone(),
            login_label,
            initial.launch_at_login_supported,
            initial.launch_at_login,
            None,
        );
        menu.append(&launch_at_login_item)?;
        menu.append(&MenuItem::with_id(
            id_open_log.clone(),
            "Open Log File",
            true,
            None,
        ))?;
        menu.append(&MenuItem::with_id(
            id_open_cfg.clone(),
            "Open Config File",
            true,
            None,
        ))?;
        let hide_label = if cfg!(target_os = "macos") {
            "Hide Menu Bar Icon"
        } else {
            "Hide Tray Icon"
        };
        menu.append(&MenuItem::with_id(id_hide.clone(), hide_label, true, None))?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id(
            id_quit.clone(),
            "Quit Logi Battery RGB",
            true,
            None,
        ))?;

        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let cmd = if event.id == id_disp_both {
                Some(AppCommand::SetDisplayMode(TrayDisplayMode::IconAndPercent))
            } else if event.id == id_disp_icon {
                Some(AppCommand::SetDisplayMode(TrayDisplayMode::IconOnly))
            } else if event.id == id_disp_text {
                Some(AppCommand::SetDisplayMode(TrayDisplayMode::TextOnly))
            } else if event.id == id_charge_bat {
                Some(AppCommand::SetChargingMode(ChargingMode::Battery))
            } else if event.id == id_charge_cyan {
                Some(AppCommand::SetChargingMode(ChargingMode::Cyan))
            } else if event.id == id_launch_login {
                Some(AppCommand::ToggleLaunchAtLogin)
            } else if event.id == id_open_log {
                Some(AppCommand::OpenLogFile)
            } else if event.id == id_open_cfg {
                Some(AppCommand::OpenConfigFile)
            } else if event.id == id_hide {
                Some(AppCommand::SetTrayVisible(false))
            } else if event.id == id_quit {
                Some(AppCommand::Quit)
            } else {
                bright_ids
                    .iter()
                    .find(|(id, _)| *id == event.id)
                    .map(|(_, level)| AppCommand::SetBrightness(*level))
            };
            if let Some(cmd) = cmd {
                debug!(?cmd, "tray menu action");
                let _ = cmd_tx.send(cmd);
            }
        }));

        let icon = render_battery_icon(None, None, false, false)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(true)
            .with_tooltip("Logi Battery RGB")
            .with_icon(icon)
            .build()?;

        let mut ui = Self {
            tray,
            status_item,
            eta_item,
            #[cfg(target_os = "macos")]
            display_icon_pct,
            #[cfg(target_os = "macos")]
            display_icon_only,
            #[cfg(target_os = "macos")]
            display_text_only,
            brightness_items,
            charging_battery,
            charging_cyan,
            launch_at_login_item,
            last_icon_key: None,
            last_visible: None,
        };
        ui.apply(initial);
        Ok(ui)
    }

    fn apply(&mut self, snap: &TraySnapshot) {
        let pct = snap.battery.as_ref().and_then(|b| b.percentage);
        let charging = snap.battery.as_ref().is_some_and(|b| {
            matches!(
                b.status,
                BatteryStatus::Charging | BatteryStatus::ChargingSlow
            )
        });

        // 1. Update dropdown status & ETA lines.
        let status_line = match (&snap.device_name, snap.online, &snap.battery) {
            (Some(name), true, Some(bat)) => {
                let charge_str = bat
                    .percentage
                    .map_or_else(|| format!("{:?}", bat.level), |p| format!("{p}%"));
                let state = match bat.status {
                    BatteryStatus::Charging | BatteryStatus::ChargingSlow => "Charging",
                    BatteryStatus::Full => "Full",
                    BatteryStatus::Error => "Fault",
                    BatteryStatus::Discharging | BatteryStatus::Unknown => "On Battery",
                };
                format!("{name} — {charge_str} ({state})")
            }
            (Some(name), false, _) => format!("{name} — Sleeping / Offline"),
            (Some(name), true, None) => format!("{name} — Reading battery…"),
            (None, _, _) => "No Logitech RGB device online".to_owned(),
        };
        self.status_item.set_text(&status_line);
        self.eta_item.set_text(&snap.eta_label);

        // 2. Update menu radio checkmarks.
        #[cfg(target_os = "macos")]
        {
            self.display_icon_pct
                .set_checked(snap.config.tray_display == TrayDisplayMode::IconAndPercent);
            self.display_icon_only
                .set_checked(snap.config.tray_display == TrayDisplayMode::IconOnly);
            self.display_text_only
                .set_checked(snap.config.tray_display == TrayDisplayMode::TextOnly);
        }
        for (level, item) in &self.brightness_items {
            item.set_checked(snap.config.brightness == *level);
        }
        self.charging_battery
            .set_checked(snap.config.charging == ChargingMode::Battery);
        self.charging_cyan
            .set_checked(snap.config.charging == ChargingMode::Cyan);
        self.launch_at_login_item.set_checked(snap.launch_at_login);

        // 3. Update tooltip (visible on hover on Windows and macOS).
        let tooltip = format!("{status_line}\n{}", snap.eta_label);
        let _ = self.tray.set_tooltip(Some(&tooltip));

        // 4. Update macOS title & icon according to display mode.
        let bar_text = if snap.online {
            match pct {
                Some(p) if charging => format!("⚡{p}%"),
                Some(p) => format!("{p}%"),
                None => "…".to_owned(),
            }
        } else {
            "—".to_owned()
        };

        let effective_display = if cfg!(target_os = "macos") {
            snap.config.tray_display
        } else if snap.config.tray_display == TrayDisplayMode::TextOnly {
            // Windows notification area does not support text-only tray titles.
            TrayDisplayMode::IconOnly
        } else {
            snap.config.tray_display
        };

        // Note: `tray-icon`'s macOS `set_title(None)` is a no-op and does not
        // clear an existing NSStatusBarButton title, so pass `Some("")` for
        // `IconOnly` to clear any previous percentage string.
        match effective_display {
            TrayDisplayMode::IconAndPercent => self.tray.set_title(Some(&bar_text)),
            TrayDisplayMode::IconOnly => self.tray.set_title(Some("")),
            TrayDisplayMode::TextOnly => self.tray.set_title(Some(&bar_text)),
        }

        let icon_key = IconCacheKey {
            pct,
            color: snap.color,
            charging,
            online: snap.online,
            display: effective_display,
        };
        if self.last_icon_key != Some(icon_key) {
            self.last_icon_key = Some(icon_key);
            if effective_display == TrayDisplayMode::TextOnly {
                if let Err(err) = self.tray.set_icon(None) {
                    warn!(error = %err, "failed to clear tray icon for text-only mode");
                }
            } else {
                match render_battery_icon(pct, snap.color, charging, snap.online) {
                    Ok(icon) => {
                        if let Err(err) = self.tray.set_icon(Some(icon)) {
                            warn!(error = %err, "failed to update tray icon");
                        }
                    }
                    Err(err) => warn!(error = %err, "failed to render tray icon"),
                }
            }
        }

        // 5. Update visibility (Hide / Show Icon).
        if self.last_visible != Some(snap.config.tray_visible) {
            self.last_visible = Some(snap.config.tray_visible);
            if let Err(err) = self.tray.set_visible(snap.config.tray_visible) {
                warn!(error = %err, "failed to change tray icon visibility");
            }
        }
    }
}

/// Run the native main-thread tray event loop, invoking `spawn_worker` with the
/// [`TrayHandle`] so the background HID++ runtime can push updates and request
/// clean exit.
pub fn run_event_loop<F>(
    initial: TraySnapshot,
    cmd_tx: mpsc::UnboundedSender<AppCommand>,
    spawn_worker: F,
) -> Result<()>
where
    F: FnOnce(TrayHandle),
{
    platform::run_event_loop(initial, cmd_tx, spawn_worker)
}

#[cfg(target_os = "macos")]
mod platform {
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex, PoisonError};

    use anyhow::Result;
    use dispatch2::DispatchQueue;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate};
    use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol};
    use tokio::sync::mpsc;
    use tracing::{error, info};

    use super::{AppCommand, TrayHandle, TraySnapshot, TrayUi};

    thread_local! {
        static MAIN_TRAY: RefCell<Option<TrayUi>> = const { RefCell::new(None) };
    }

    struct DelegateIvars {
        shared: Arc<Mutex<TraySnapshot>>,
        cmd_tx: mpsc::UnboundedSender<AppCommand>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = DelegateIvars]
        struct AppDelegate;

        unsafe impl NSObjectProtocol for AppDelegate {}

        unsafe impl NSApplicationDelegate for AppDelegate {
            #[unsafe(method(applicationDidFinishLaunching:))]
            fn did_finish_launching(&self, _notification: &NSNotification) {
                let snap = self
                    .ivars()
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if snap.quit {
                    let mtm = MainThreadMarker::from(self);
                    NSApplication::sharedApplication(mtm).terminate(None);
                    return;
                }
                match TrayUi::build(self.ivars().cmd_tx.clone(), &snap) {
                    Ok(ui) => {
                        MAIN_TRAY.with(|slot| *slot.borrow_mut() = Some(ui));
                    }
                    Err(err) => {
                        error!(error = %err, "failed to create macOS menu bar icon");
                    }
                }
            }

            #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
            fn should_handle_reopen(
                &self,
                _sender: &NSApplication,
                _has_visible_windows: bool,
            ) -> bool {
                info!("reopen event received; showing menu bar icon");
                let _ = self.ivars().cmd_tx.send(AppCommand::SetTrayVisible(true));
                true
            }
        }
    );

    impl AppDelegate {
        fn new(
            mtm: MainThreadMarker,
            shared: Arc<Mutex<TraySnapshot>>,
            cmd_tx: mpsc::UnboundedSender<AppCommand>,
        ) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(DelegateIvars { shared, cmd_tx });
            unsafe { msg_send![super(this), init] }
        }
    }

    pub fn run_event_loop<F>(
        initial: TraySnapshot,
        cmd_tx: mpsc::UnboundedSender<AppCommand>,
        spawn_worker: F,
    ) -> Result<()>
    where
        F: FnOnce(TrayHandle),
    {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| anyhow::anyhow!("macOS tray loop must run on the main thread"))?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        let shared = Arc::new(Mutex::new(initial));
        let delegate = AppDelegate::new(mtm, Arc::clone(&shared), cmd_tx);
        app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let wake_shared = Arc::clone(&shared);
        let handle = TrayHandle {
            shared: Arc::clone(&shared),
            wake: Arc::new(move || {
                let shared_for_main = Arc::clone(&wake_shared);
                DispatchQueue::main().exec_async(move || {
                    let snap = shared_for_main
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    if snap.quit {
                        MAIN_TRAY.with(|slot| *slot.borrow_mut() = None);
                        if let Some(mtm) = MainThreadMarker::new() {
                            NSApplication::sharedApplication(mtm).terminate(None);
                        }
                        return;
                    }
                    MAIN_TRAY.with(|slot| {
                        if let Some(ui) = slot.borrow_mut().as_mut() {
                            ui.apply(&snap);
                        }
                    });
                });
            }),
        };

        spawn_worker(handle);
        app.run();
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::sync::{Arc, Mutex, PoisonError};

    use anyhow::Result;
    use tokio::sync::mpsc;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_APP, WM_QUIT,
    };

    use super::{AppCommand, TrayHandle, TraySnapshot, TrayUi};

    const WM_TRAY_UPDATE: u32 = WM_APP + 1;

    pub fn run_event_loop<F>(
        initial: TraySnapshot,
        cmd_tx: mpsc::UnboundedSender<AppCommand>,
        spawn_worker: F,
    ) -> Result<()>
    where
        F: FnOnce(TrayHandle),
    {
        let main_tid = unsafe { GetCurrentThreadId() };
        let shared = Arc::new(Mutex::new(initial.clone()));
        let mut ui = TrayUi::build(cmd_tx, &initial)?;

        let handle = TrayHandle {
            shared: Arc::clone(&shared),
            wake: Arc::new(move || unsafe {
                let _ = PostThreadMessageW(main_tid, WM_TRAY_UPDATE, 0, 0);
            }),
        };

        spawn_worker(handle);

        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            let ret = unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) };
            if ret <= 0 || msg.message == WM_QUIT {
                break;
            }
            if msg.message == WM_TRAY_UPDATE {
                let snap = shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if snap.quit {
                    break;
                }
                ui.apply(&snap);
                continue;
            }
            unsafe {
                TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use std::sync::{Arc, Condvar, Mutex, PoisonError};

    use anyhow::Result;
    use tokio::sync::mpsc;

    use super::{AppCommand, TrayHandle, TraySnapshot};

    pub fn run_event_loop<F>(
        initial: TraySnapshot,
        _cmd_tx: mpsc::UnboundedSender<AppCommand>,
        spawn_worker: F,
    ) -> Result<()>
    where
        F: FnOnce(TrayHandle),
    {
        let shared = Arc::new(Mutex::new(initial));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let done_wake = Arc::clone(&done);
        let shared_wake = Arc::clone(&shared);
        let handle = TrayHandle {
            shared,
            wake: Arc::new(move || {
                let quit = shared_wake
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .quit;
                if quit {
                    let (lock, cvar) = &*done_wake;
                    *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                    cvar.notify_all();
                }
            }),
        };
        spawn_worker(handle);
        let (lock, cvar) = &*done;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*guard {
            guard = cvar.wait(guard).unwrap_or_else(PoisonError::into_inner);
        }
        Ok(())
    }
}
