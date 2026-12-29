# logi-battery-rgb

A minimal, standalone, event-driven background daemon that maps a Logitech HID++ RGB mouse's live battery percentage to its LED colour — with **no Logitech G HUB**, **no desktop app**, **no networking**, and **no Accessibility / Camera permissions**.

Tested on a **Logitech G305 X SUPERLIGHT** over its LIGHTSPEED receiver (`046d:c547`), and compatible with Logitech HID++ 2.0 devices exposing battery (`0x1004` / `0x1000` / `0x1001` / `0x1F20`) and RGB lighting (`0x8070` / `0x8071` / `0x8081` / `0x8080`) features.

## Features

- **Event-driven, near-zero idle overhead:** Listens for HID++ push broadcasts (`0x1004` UnifiedBattery / `0x1000` BatteryStatus, `0x1D4B` WirelessDeviceStatus, and receiver `0x41` connection events) plus OS USB/Bluetooth hotplug instead of aggressive polling.
- **Instant wake-from-sleep restore:** Deep sleep clears volatile RGB RAM on the mouse. When the mouse wakes or reconnects (receiver `0x41` / `0x1D4B` events) or the receiver is re-plugged (OS hotplug), the daemon immediately re-applies the current battery colour. A macOS host sleep is also detected (wall-clock vs. monotonic drift) and forces a re-apply on the next event or fallback tick.
- **Safety-net fallback:** A slow 10-minute timer (`--fallback-secs 600`) catches any dropped wireless broadcast.
- **No flash wear & clean exit:** Writes RGB volatilely (RAM only) and releases any `0x8071` software-control lease back to firmware on `Ctrl+C` or `SIGTERM` (not with `--once`, which leaves the colour in place).
- **Tiny, auditable footprint:** ~2.5 MB stripped release binary linking only `IOKit`, `CoreFoundation`, `Foundation`, `libobjc`, `libiconv`, and `libSystem` on macOS (zero HTTP/TLS/mDNS/GUI/Accessibility frameworks — verifiable with `otool -L`).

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
- **macOS permissions:** **None required** for USB LIGHTSPEED receivers (such as the G305 X's `046d:c547`), because macOS allows opening Logitech's vendor-defined HID++ interface without Input Monitoring. Only Bluetooth-direct devices or keyboards that share an `IOHIDDevice` with standard input usages require **Input Monitoring**. No Accessibility or Camera permissions are ever required. Quit Logitech G HUB / Logi Options+ so they do not compete for exclusive HID++ access.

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

# Run continuously in the foreground (auto-detects your RGB + battery device)
./target/release/logi-battery-rgb --brightness 80

# Target a specific device when multiple Logitech RGB devices are connected
./target/release/logi-battery-rgb --device g305 --brightness 80

# Dry-run: log battery events and computed colours without writing to the LED
./target/release/logi-battery-rgb --dry-run
```

### CLI Options

| Flag | Default | Description |
|---|---|---|
| `--device <NAME>` | auto-detect | Case-insensitive device name substring (e.g. `g305`) |
| `--brightness <0..=100>` | `100` | LED brightness percentage |
| `--charging <battery\|cyan>` | `battery` | Follow battery % while charging, or show cyan |
| `--fallback-secs <SECS>` | `600` | Slow safety-net reconciliation interval in seconds (min `5`) |
| `--method <auto\|effects\|perkey\|perkeyv2>` | `auto` | Override HID++ lighting protocol path |
| `--once` | `false` | Apply once and exit (keeps any `0x8071` software control so the colour stays) |
| `--demo` | `false` | Sweep simulated battery states on the live device |
| `--demo-step-ms <MS>` | `1500` | Delay between `--demo` steps (min `100`) |
| `--dry-run` | `false` | Print computed colours without touching the LED |
| `--log-file <PATH>` | stderr | Write structured logs to a size-rotated file instead of stderr |
| `--log-max-kb <KIB>` | `1024` | Max log file size in KiB before rotation (`16`–`102400`) |
| `--log-backups <N>` | `3` | Number of rotated backups to keep (`.1`..`.N`, `0`–`20`) |
| `--print-plist <BINARY_PATH>` | — | Print a macOS LaunchAgent plist (forwarding `--device`, `--brightness`, `--charging`, `--method`, `--fallback-secs`, `--log-file`, `--log-max-kb`, `--log-backups`) and exit |

## Install as a macOS Background Service (`LaunchAgent`)

```bash
./install-service.sh --brightness 80
```

This builds the release binary, installs it to `~/.local/bin/logi-battery-rgb`, writes `~/Library/LaunchAgents/local.logi-battery-rgb.plist`, and loads it into your user `launchd` session (`gui/<uid>`).

**macOS permissions:** USB LIGHTSPEED receivers work with no privacy permissions required. Only if your device isn't detected (e.g., Bluetooth-direct or a keyboard):
1. Open **System Settings → Privacy & Security → Input Monitoring**.
2. Click **`+`**, press **`⌘⇧G`**, and select `~/.local/bin/logi-battery-rgb`.
3. Restart the service:
   ```bash
   launchctl kickstart -k gui/$(id -u)/local.logi-battery-rgb
   ```

Logs are written to `~/Library/Logs/logi-battery-rgb.log` with built-in size-based rotation (default **1 MiB** per file × **3** rotated backups = **4 MiB** hard cap; unexpected pre-init stderr/panics go to `~/Library/Logs/logi-battery-rgb-stderr.log`). You can watch live logs with `tail -F ~/Library/Logs/logi-battery-rgb.log`.

To uninstall completely:

```bash
./uninstall-service.sh
```

## Verify Zero Network / GUI / Accessibility Links (macOS)

```bash
otool -L target/release/logi-battery-rgb
```

Expected output links only `IOKit`, `CoreFoundation`, `Foundation`, `libobjc`, `libiconv`, and `libSystem`.

## Credits & Attribution

This project relies on the HID++ transport and device crates from **[AprilNEA/OpenLogi](https://github.com/AprilNEA/OpenLogi)** (`MIT OR Apache-2.0`) and `openlogi-hidpp` (forked from **[lus/logy](https://github.com/lus/logy)**, `0BSD`). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for full notices.

Logitech, Logitech G, LIGHTSPEED, and LIGHTSYNC are trademarks of Logitech International S.A. This project is independent and unaffiliated with Logitech.

## License

Dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
