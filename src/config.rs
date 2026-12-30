//! Persisted TOML user configuration and cross-platform application paths.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::color::ChargingMode;
use crate::log::{DEFAULT_BACKUPS, DEFAULT_MAX_BYTES};

/// How the menu bar / tray item renders its visual indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum TrayDisplayMode {
    /// Coloured battery icon + percentage text (macOS title; icon + tooltip on Windows).
    #[default]
    IconAndPercent,
    /// Coloured battery icon only (full details in dropdown / tooltip).
    IconOnly,
    /// Percentage text only on macOS (minimal monochrome/text in menu bar; icon fallback on Windows).
    TextOnly,
}

/// Persisted user configuration stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Optional device name substring to target (empty / `None` = auto-detect).
    pub device: Option<String>,
    /// LED brightness percentage (`0`–`100`).
    pub brightness: u8,
    /// Charging RGB behaviour (`battery` or `cyan`).
    pub charging: ChargingMode,
    /// Menu bar / system tray visual style.
    pub tray_display: TrayDisplayMode,
    /// Whether the menu bar / system tray icon is currently visible.
    pub tray_visible: bool,
    /// Safety-net fallback reconciliation interval in seconds.
    pub fallback_secs: u64,
    /// Maximum rotating log file size in KiB.
    pub log_max_kb: u32,
    /// Number of rotated log backups to keep.
    pub log_backups: u8,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            device: None,
            brightness: 80,
            charging: ChargingMode::Battery,
            tray_display: TrayDisplayMode::IconAndPercent,
            tray_visible: true,
            fallback_secs: 600,
            log_max_kb: u32::try_from(DEFAULT_MAX_BYTES / 1024).unwrap_or(1024),
            log_backups: u8::try_from(DEFAULT_BACKUPS).unwrap_or(3),
        }
    }
}

impl AppConfig {
    /// Load `config.toml` from `path`, returning defaults when absent.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw =
            fs::read_to_string(path).with_context(|| format!("read config {}", path.display()))?;
        let mut parsed: Self =
            toml::from_str(&raw).with_context(|| format!("parse config {}", path.display()))?;
        parsed.sanitize();
        Ok(parsed)
    }

    /// Persist `self` atomically to `path` (write temp + rename).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("create config dir {}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self).context("serialize config.toml")?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body).with_context(|| format!("write temp config {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("commit config {}", path.display()))?;
        Ok(())
    }

    fn sanitize(&mut self) {
        self.brightness = self.brightness.min(100);
        self.fallback_secs = self.fallback_secs.max(5);
        self.log_max_kb = self.log_max_kb.clamp(16, 102_400);
        self.log_backups = self.log_backups.min(20);
        if self.device.as_deref().is_some_and(|s| s.trim().is_empty()) {
            self.device = None;
        }
    }
}

/// Platform-standard config/data directory:
/// - macOS: `~/Library/Application Support/logi-battery-rgb`
/// - Windows: `%APPDATA%\logi-battery-rgb`
/// - Other Unix: `$XDG_CONFIG_HOME/logi-battery-rgb` or `~/.config/logi-battery-rgb`
#[must_use]
pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("logi-battery-rgb");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.is_empty()
        {
            return PathBuf::from(appdata).join("logi-battery-rgb");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("logi-battery-rgb");
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home).join(".config").join("logi-battery-rgb");
        }
    }
    std::env::temp_dir().join("logi-battery-rgb")
}

/// Path to `config.toml`.
#[must_use]
pub fn config_path() -> PathBuf {
    app_data_dir().join("config.toml")
}

/// Path to `battery-stats.json` (persisted discharge/charge rate telemetry).
#[must_use]
pub fn stats_path() -> PathBuf {
    app_data_dir().join("battery-stats.json")
}

/// Platform-standard default rotating log file path:
/// - macOS: `~/Library/Logs/logi-battery-rgb.log`
/// - Windows: `%LOCALAPPDATA%\logi-battery-rgb\logs\logi-battery-rgb.log`
/// - Other Unix: `~/.local/state/logi-battery-rgb/logi-battery-rgb.log`
#[must_use]
pub fn default_log_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Logs")
                .join("logi-battery-rgb.log");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local)
                .join("logi-battery-rgb")
                .join("logs")
                .join("logi-battery-rgb.log");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("logi-battery-rgb")
                .join("logi-battery-rgb.log");
        }
    }
    std::env::temp_dir().join("logi-battery-rgb.log")
}

/// Path to the Unix control socket (unused on Windows, which uses a Named Pipe).
#[cfg(unix)]
#[must_use]
pub fn control_socket_path() -> PathBuf {
    app_data_dir().join("control.sock")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{AppConfig, TrayDisplayMode};
    use crate::color::ChargingMode;

    #[test]
    fn config_roundtrips_and_sanitizes() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "logi-battery-rgb-cfg-{}-{nanos}",
            std::process::id()
        ));
        let path = dir.join("config.toml");

        let cfg = AppConfig {
            device: Some("g305".to_owned()),
            brightness: 60,
            charging: ChargingMode::Cyan,
            tray_display: TrayDisplayMode::TextOnly,
            tray_visible: false,
            fallback_secs: 300,
            log_max_kb: 512,
            log_backups: 5,
        };
        cfg.save(&path).expect("save");
        let loaded = AppConfig::load(&path).expect("load");
        assert_eq!(loaded, cfg);

        // Out-of-range values are clamped on load.
        fs::write(
            &path,
            "brightness = 250\nfallback_secs = 1\ndevice = \"   \"\n",
        )
        .expect("write");
        let sanitized = AppConfig::load(&path).expect("load sanitized");
        assert_eq!(sanitized.brightness, 100);
        assert_eq!(sanitized.fallback_secs, 5);
        assert_eq!(sanitized.device, None);

        let _ = fs::remove_dir_all(&dir);
    }
}
