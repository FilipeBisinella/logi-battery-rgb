# logi-battery-rgb

A minimal, standalone, event-driven menu bar (macOS) and system tray (Windows) app that maps a Logitech HID++ RGB mouse's live battery percentage to its LED colour — with **no Logitech G HUB**, **no OpenLogi runtime**, **no networking**, and **no Accessibility / Camera permissions**.

Tested on macOS with a **Logitech G305 X SUPERLIGHT** over its LIGHTSPEED receiver (`046d:c547`), and compatible with Logitech HID++ 2.0 devices exposing battery (`0x1004` / `0x1000` / `0x1001` / `0x1F20`) and RGB lighting (`0x8070` / `0x8071` / `0x8081` / `0x8080`) features. **Windows support compiles and passes CI tests, but has not yet been tested on real Windows hardware.**

## Features

- **Native Menu Bar (macOS) & System Tray (Windows) app:**
  - Live coloured battery icon matching your mouse's current battery colour (with a lightning bolt while charging and muted outline while asleep/offline).
  - Configurable macOS menu bar style: **Icon + Percentage**, **Icon Only**, or **Text Only** (persisted in `config.toml`; on Windows, the tray icon shows full live details on hover and in the click menu).
  - **Active-time discharging ETA & charging ETA:** Tracks **awake/online mouse time only** (automatically pausing whenever the mouse sleeps or powers off) and learns per-device discharge and charge rates in `battery-stats.json` to display `~Xh Ym active left` while discharging and `~Xm to full` while charging.
  - **Built-in Launch at Login:** Toggle **Launch at Login** directly inside the menu bar / tray dropdown — uses Apple's native `SMAppService` (**System Settings → General → Login Items**) on macOS 13+ and `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows, with no install scripts or plist files.
  - **Live settings menu:** Change LED brightness (`100%`–`0%`), charging behaviour (`Battery Gradient` / `Cyan`), display style, open the log or config file, or quit directly from the dropdown — all saved automatically to `config.toml`.
  - **Hide / Show anytime like a proper app:** Click **Hide Menu Bar Icon** / **Hide Tray Icon** to run invisibly while RGB control keeps working. Re-opening **Logi Battery RGB** from **Spotlight / Applications** (macOS) or running the `.exe` again (Windows) — or passing `--show-tray` — immediately brings the icon back via local single-instance IPC (Unix socket on macOS, Named Pipe on Windows).
- **Event-driven, near-zero idle overhead:** Listens for HID++ push broadcasts (`0x1004` UnifiedBattery / `0x1000` BatteryStatus, `0x1D4B` WirelessDeviceStatus, and receiver `0x41` connection events) plus OS USB/Bluetooth hotplug instead of aggressive polling.
- **Instant wake-from-sleep restore:** Deep sleep clears volatile RGB RAM on the mouse. When the mouse wakes or reconnects (receiver `0x41` / `0x1D4B` events) or the receiver is re-plugged (OS hotplug), the app immediately re-applies the current battery colour. Host sleep is also detected (wall-clock vs. monotonic drift) and forces a re-apply on the next event or fallback tick.
- **Safety-net fallback:** A slow 10-minute timer (`--fallback-secs 600`) catches any dropped wireless broadcast.
- **No flash wear & clean exit:** Writes RGB volatilely (RAM only) and releases any `0x8071` software-control lease back to firmware on Quit, `Ctrl+C`, or `SIGTERM` (not with `--once`, which leaves the colour in place).
- **Tiny, auditable, zero-network footprint:** Native AppKit (`NSStatusItem`) on macOS and Win32 on Windows — no Electron, no webview, no HTTP/TLS/mDNS crates, no Accessibility/Camera frameworks (verifiable on macOS with `otool -L`).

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

## Install

### macOS (macOS 13+, Apple Silicon & Intel)

1. Download **`Logi-Battery-RGB-*-macos-universal.dmg`** from [GitHub Releases](https://github.com/FilipeBisinella/logi-battery-rgb/releases) (or build locally from source with `./scripts/package-macos.sh`, requires **Rust 1.99+**).
2. Open the `.dmg` and drag **Logi Battery RGB.app** into **Applications**.
3. Open **Logi Battery RGB** from Applications or Spotlight, then enable **Launch at Login** in its menu bar dropdown.

> **Note on unsigned GitHub downloads:** Because releases are ad-hoc signed (no paid Apple Developer ID notarization), macOS Gatekeeper may quarantine a `.dmg` downloaded from the web on first open. Clear the quarantine attribute once with:
> ```bash
> xattr -cr "/Applications/Logi Battery RGB.app"
> ```
> Building locally with `./scripts/package-macos.sh` skips Gatekeeper quarantine completely.

**macOS permissions:** **None required** for USB LIGHTSPEED receivers (such as the G305 X's `046d:c547`), because macOS allows opening Logitech's vendor-defined HID++ interface without Input Monitoring. Only Bluetooth-direct devices or keyboards require adding **Logi Battery RGB.app** under **System Settings → Privacy & Security → Input Monitoring**. No Accessibility or Camera permissions are ever required. Quit Logitech G HUB / Logi Options+ so they do not compete for exclusive HID++ access.

**Files (macOS):**
- Config: `~/Library/Application Support/logi-battery-rgb/config.toml`
- ETA history: `~/Library/Application Support/logi-battery-rgb/battery-stats.json`
- Logs: `~/Library/Logs/logi-battery-rgb.log` (auto-rotated, 1 MiB × 3 backups)

To uninstall on macOS, disable **Launch at Login** (or remove it from **System Settings → General → Login Items**), quit the app, and drag **Logi Battery RGB.app** to the Trash.

### Windows (Windows 10 / 11 — Untested)

> [!WARNING]
> **Windows support is currently untested on real hardware.** It compiles cleanly and passes unit tests + `clippy` on `windows-latest` CI, but HID++ hardware interaction, tray rendering, and Named Pipe IPC have not been verified on a physical Windows machine yet. Prebuilt Windows release binaries are skipped until tested.

1. Build the standalone release binary from source (requires **Rust 1.99+**):
   ```powershell
   git clone https://github.com/FilipeBisinella/logi-battery-rgb.git
   cd logi-battery-rgb
   cargo build --release
   ```
2. Copy `target\release\logi-battery-rgb.exe` wherever you keep standalone utilities (e.g. `%LOCALAPPDATA%\Programs\Logi Battery RGB.exe`) and double-click it — no console window flashes, and no admin rights are required.
3. Click the tray icon and enable **Launch at Login** to start automatically with Windows.

**Files (Windows):**
- Config: `%APPDATA%\logi-battery-rgb\config.toml`
- ETA history: `%APPDATA%\logi-battery-rgb\battery-stats.json`
- Logs: `%LOCALAPPDATA%\logi-battery-rgb\logs\logi-battery-rgb.log` (auto-rotated, 1 MiB × 3 backups)

To uninstall on Windows, uncheck **Launch at Login**, click **Quit Logi Battery RGB**, and delete the `.exe`.

## CLI & Foreground Usage

When invoked with CLI flags (including on Windows, where it attaches to the parent terminal), you can run one-shot previews or control a running instance:

```bash
# Preview the full 100% -> 5% -> charging -> full sweep on your mouse
./target/release/logi-battery-rgb --demo

# Run headless without a tray icon
./target/release/logi-battery-rgb --no-tray --brightness 80

# Control an already-running instance
./target/release/logi-battery-rgb --hide-tray
./target/release/logi-battery-rgb --show-tray
./target/release/logi-battery-rgb --toggle-tray
./target/release/logi-battery-rgb --quit-running

# Dry-run: log battery events and computed colours without writing to the LED
./target/release/logi-battery-rgb --dry-run
```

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
| `--log-file <PATH>` | auto / stderr | Write structured logs to a size-rotated file (auto-enabled for GUI launches) |
| `--log-max-kb <KIB>` | `1024` | Max log file size in KiB before rotation (`16`–`102400`) |
| `--log-backups <N>` | `3` | Number of rotated backups to keep (`.1`..`.N`, `0`–`20`) |

## Verify Zero Network / Accessibility Links (macOS)

```bash
otool -L target/release/logi-battery-rgb
```

Expected output links only `IOKit`, `ServiceManagement`, `CoreGraphics`, `AppKit`, `Foundation`, `CoreFoundation`, `libSystem`, `libobjc`, and `libiconv` — zero networking (`CFNetwork`/`Security`), Camera, or Accessibility libraries.

## Credits & Attribution

This project relies on the HID++ transport and device crates from **[AprilNEA/OpenLogi](https://github.com/AprilNEA/OpenLogi)** (`MIT OR Apache-2.0`), `openlogi-hidpp` (forked from **[lus/logy](https://github.com/lus/logy)**, `0BSD`), and native tray/menu crates **[tray-icon](https://github.com/tauri-apps/tray-icon)** & **[muda](https://github.com/tauri-apps/muda)** (`MIT OR Apache-2.0`). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for full notices.

Logitech, Logitech G, LIGHTSPEED, and LIGHTSYNC are trademarks of Logitech International S.A. This project is independent and unaffiliated with Logitech.

## License

Dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
