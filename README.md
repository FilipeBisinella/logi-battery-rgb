# logi-battery-rgb

A minimal, standalone, event-driven menu bar / system tray app and daemon for **macOS** and **Windows** that maps a Logitech HID++ RGB mouse's live battery percentage to its LED colour — with **no Logitech G HUB**, **no OpenLogi runtime**, **no networking**, and **no Accessibility / Camera permissions**.

Tested on a **Logitech G305 X SUPERLIGHT** over its LIGHTSPEED receiver (`046d:c547`), and compatible with Logitech HID++ 2.0 devices exposing battery (`0x1004` / `0x1000` / `0x1001` / `0x1F20`) and RGB lighting (`0x8070` / `0x8071` / `0x8081` / `0x8080`) features.

## Features

- **Native Menu Bar (macOS) & System Tray (Windows) app:**
  - Live coloured battery icon matching your mouse's current battery colour (with a lightning bolt while charging and muted outline while asleep/offline).
  - Configurable macOS menu bar style: **Icon + Percentage**, **Icon Only**, or **Text Only** (persisted in `config.toml`; on Windows, the tray icon shows full live details on hover and in the click menu).
  - **Active-time discharging ETA & charging ETA:** Tracks **awake/online mouse time only** (automatically pausing whenever the mouse sleeps or powers off) and learns per-device discharge and charge rates in `battery-stats.json` to display `~Xh Ym active left` while discharging and `~Xm to full` while charging.
  - **Live settings menu:** Change LED brightness (`100%`–`0%`), charging behaviour (`Battery Gradient` / `Cyan`), display style, open the log or config file, or quit directly from the tray dropdown — all saved automatically to `config.toml`.
  - **Hide / Show anytime like a proper app:** Click **Hide Menu Bar Icon** / **Hide Tray Icon** to run completely invisibly while RGB control keeps working. Re-opening **Logi Battery RGB** from **Spotlight / Applications** (macOS) or the **Start Menu** (Windows) — or running `logi-battery-rgb --show-tray` — immediately brings the icon back via local single-instance IPC (Unix socket on macOS, Named Pipe on Windows).
- **Event-driven, near-zero idle overhead:** Listens for HID++ push broadcasts (`0x1004` UnifiedBattery / `0x1000` BatteryStatus, `0x1D4B` WirelessDeviceStatus, and receiver `0x41` connection events) plus OS USB/Bluetooth hotplug instead of aggressive polling.
- **Instant wake-from-sleep restore:** Deep sleep clears volatile RGB RAM on the mouse. When the mouse wakes or reconnects (receiver `0x41` / `0x1D4B` events) or the receiver is re-plugged (OS hotplug), the app immediately re-applies the current battery colour. Host sleep is also detected (wall-clock vs. monotonic drift) and forces a re-apply on the next event or fallback tick.
- **Safety-net fallback:** A slow 10-minute timer (`--fallback-secs 600`) catches any dropped wireless broadcast.
- **No flash wear & clean exit:** Writes RGB volatilely (RAM only) and releases any `0x8071` software-control lease back to firmware on Quit, `Ctrl+C`, or `SIGTERM` (not with `--once`, which leaves the colour in place).
- **Tiny, auditable, zero-network footprint:** ~3.4 MB stripped release binary using native AppKit (`NSStatusItem`) on macOS and Win32 on Windows — no Electron, no webview, no HTTP/TLS/mDNS crates, no Accessibility/Camera frameworks (verifiable on macOS with `otool -L`).

## Colour Curve

| Battery | Colour | Hex |
|---|---|---|
| `100%` | Green | `#00ff00` |
| `55%` | Yellow | `#ffdc00` |
| `25%` | Orange | `#ff6600` |
| `<= 10%` | Red | `#ff0000` |
| Charging (`--charging battery`, default) | Live battery % gradient | climbs red → green |
| Charging (`--charging cyan`) | Cyan (`#00b4ff`), green when full | `#00b4ff` / `#00ff00` |
| Firmware charging fault | Magenta | `#ff00ff` |

Percentages between stops are smoothly interpolated in RGB space, then scaled by `--brightness`.

## Requirements

- **Rust 1.99+** (`rustup update stable`)
- **macOS 13+** or **Windows 10/11**
- **macOS permissions:** **None required** for USB LIGHTSPEED receivers (such as the G305 X's `046d:c547`), because macOS allows opening Logitech's vendor-defined HID++ interface without Input Monitoring. Only Bluetooth-direct devices or keyboards that share an `IOHIDDevice` with standard input usages require **Input Monitoring**. No Accessibility or Camera permissions are ever required.
- Quit Logitech G HUB / Logi Options+ so they do not compete for exclusive HID++ access.

## Build & Run

```bash
git clone https://github.com/FilipeBisinella/logi-battery-rgb.git
cd logi-battery-rgb
cargo build --release
```

### Foreground usage

```bash
# Preview the full 100% -> 5% -> charging -> full sweep on your mouse
./target/release/logi-battery-rgb --demo

# Run with the menu bar / tray icon (auto-detects your RGB + battery device)
./target/release/logi-battery-rgb

# Override settings for this run (or run headless without a tray icon)
./target/release/logi-battery-rgb --brightness 80 --tray-display icon-only
./target/release/logi-battery-rgb --no-tray --brightness 80

# Control an already-running instance
./target/release/logi-battery-rgb --hide-tray
./target/release/logi-battery-rgb --show-tray
./target/release/logi-battery-rgb --toggle-tray
./target/release/logi-battery-rgb --quit-running

# Dry-run: log battery events and computed colours without writing to the LED
./target/release/logi-battery-rgb --dry-run
```

### CLI Options

Unpassed preference flags inherit values from `config.toml` (defaults shown below). Passing a flag explicitly overrides `config.toml` for that run.

| Flag | Default | Description |
|---|---|---|
| `--device <NAME>` | auto-detect | Case-insensitive device name substring (e.g. `g305`) |
| `--brightness <0..=100>` | `80` | LED brightness percentage |
| `--charging <battery\|cyan>` | `battery` | Follow battery % while charging, or show cyan |
| `--tray-display <icon-and-percent\|icon-only\|text-only>` | `icon-and-percent` | Menu bar display style on macOS |
| `--fallback-secs <SECS>` | `600` | Slow safety-net reconciliation interval in seconds (min `5`) |
| `--method <auto\|effects\|perkey\|perkeyv2>` | `auto` | Override HID++ lighting protocol path |
| `--no-tray` | `false` | Run headless without a menu bar / system tray icon |
| `--show-tray` | — | Tell the running instance to show its tray icon and exit |
| `--hide-tray` | — | Tell the running instance to hide its tray icon and exit |
| `--toggle-tray` | — | Tell the running instance to toggle its tray icon and exit |
| `--quit-running` | — | Ask the running instance to shut down cleanly and exit |
| `--once` | `false` | Apply once and exit (keeps any `0x8071` software control so the colour stays) |
| `--demo` | `false` | Sweep simulated battery states on the live device |
| `--demo-step-ms <MS>` | `1500` | Delay between `--demo` steps (min `100`) |
| `--dry-run` | `false` | Print computed colours without touching the LED |
| `--log-file <PATH>` | auto / stderr | Write structured logs to a size-rotated file (auto-enabled for GUI / LaunchAgent launches) |
| `--log-max-kb <KIB>` | `1024` | Max log file size in KiB before rotation (`16`–`102400`) |
| `--log-backups <N>` | `3` | Number of rotated backups to keep (`.1`..`.N`, `0`–`20`) |
| `--print-plist <BINARY_PATH>` | — | Print a macOS LaunchAgent plist (forwarding any explicitly passed override flags) and exit |

## Install on macOS (`.app` Bundle + LaunchAgent)

```bash
./install-service.sh
```

(Any flags passed to `./install-service.sh`, such as `--brightness 80` or `--no-tray`, are forwarded to the LaunchAgent; omitting them lets menu bar changes persist via `config.toml`.)

This builds the release binary, packages `Logi Battery RGB.app` (with `LSUIElement = true` so it never clutters your Dock) into `/Applications` (or `~/Applications` if `/Applications` isn't writable — zero `sudo`), symlinks `~/.local/bin/logi-battery-rgb`, writes `~/Library/LaunchAgents/local.logi-battery-rgb.plist`, and loads it into your user `launchd` session (`gui/<uid>`).

- **Hide / Show the menu bar icon:** Choose **Hide Menu Bar Icon** in the dropdown. To bring it back anytime, open **Logi Battery RGB** from **Spotlight** / Applications, or run `logi-battery-rgb --show-tray`.
- **Quit vs. crash restart:** The LaunchAgent uses `KeepAlive = { SuccessfulExit = false }`, so clicking **Quit Logi Battery RGB** actually exits cleanly while unexpected crashes still auto-restart.
- **Files:**
  - Config: `~/Library/Application Support/logi-battery-rgb/config.toml`
  - ETA history: `~/Library/Application Support/logi-battery-rgb/battery-stats.json`
  - Logs: `~/Library/Logs/logi-battery-rgb.log` (auto-rotated, default **1 MiB** × **3** backups = **4 MiB** hard cap; unexpected pre-init stderr/panics go to `~/Library/Logs/logi-battery-rgb-stderr.log`). Watch live with `tail -F ~/Library/Logs/logi-battery-rgb.log`.

**macOS permissions:** USB LIGHTSPEED receivers work with no privacy permissions required. Only if your device isn't detected (e.g., Bluetooth-direct or a keyboard):
1. Open **System Settings → Privacy & Security → Input Monitoring**.
2. Click **`+`** and select `/Applications/Logi Battery RGB.app` (or `~/Applications/Logi Battery RGB.app`).
3. Restart the service:
   ```bash
   launchctl kickstart -k gui/$(id -u)/local.logi-battery-rgb
   ```

To uninstall on macOS:

```bash
./uninstall-service.sh
```

## Install on Windows (Tray App + Auto-Start, No Admin Required)

Open PowerShell in the cloned repo and run:

```powershell
.\install-windows.ps1
```

This builds the release binary (using `windows_subsystem = "windows"` so no console window flashes on startup, while still attaching to the parent console when invoked with CLI flags like `--demo` or `--help`), installs it to `%LOCALAPPDATA%\logi-battery-rgb\logi-battery-rgb.exe`, creates a **Start Menu** shortcut (**Logi Battery RGB**), adds a per-user auto-start entry under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, and launches the tray app immediately.

- **Hide / Show the tray icon:** Choose **Hide Tray Icon** in the tray menu. To show it again, open **Logi Battery RGB** from the **Start Menu** or run `"$env:LOCALAPPDATA\logi-battery-rgb\logi-battery-rgb.exe" --show-tray`.
- **Files:**
  - Config: `%APPDATA%\logi-battery-rgb\config.toml`
  - ETA history: `%APPDATA%\logi-battery-rgb\battery-stats.json`
  - Logs: `%LOCALAPPDATA%\logi-battery-rgb\logs\logi-battery-rgb.log` (auto-rotated, 1 MiB × 3 backups)

To uninstall on Windows:

```powershell
.\uninstall-windows.ps1
```

## Verify Zero Network / Accessibility Links (macOS)

```bash
otool -L target/release/logi-battery-rgb
```

Expected output links only `IOKit`, `CoreGraphics`, `AppKit`, `Foundation`, `CoreFoundation`, `libSystem`, `libobjc`, and `libiconv` — zero networking (`CFNetwork`/`Security`), Camera, or Accessibility libraries.

## Credits & Attribution

This project relies on the HID++ transport and device crates from **[AprilNEA/OpenLogi](https://github.com/AprilNEA/OpenLogi)** (`MIT OR Apache-2.0`), `openlogi-hidpp` (forked from **[lus/logy](https://github.com/lus/logy)**, `0BSD`), and native tray/menu crates **[tray-icon](https://github.com/tauri-apps/tray-icon)** & **[muda](https://github.com/tauri-apps/muda)** (`MIT OR Apache-2.0`). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for full notices.

Logitech, Logitech G, LIGHTSPEED, and LIGHTSYNC are trademarks of Logitech International S.A. This project is independent and unaffiliated with Logitech.

## License

Dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
