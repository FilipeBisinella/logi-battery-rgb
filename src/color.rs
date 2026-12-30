//! Pure battery-to-RGB color mapping and brightness scaling.

use clap::ValueEnum;
use openlogi_core::color::Rgb;
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};
use serde::{Deserialize, Serialize};

/// Colour shown while charging in [`ChargingMode::Cyan`].
pub const CHARGING_CYAN: Rgb = Rgb::new(0x00, 0xb4, 0xff);
/// Colour shown when the firmware reports a charging fault.
pub const CHARGING_ERROR: Rgb = Rgb::new(0xff, 0x00, 0xff);
/// Colour shown when charge is complete (`BatteryStatus::Full`).
pub const FULL_GREEN: Rgb = Rgb::new(0x00, 0xff, 0x00);

/// Discharging battery percentage stops `(percent, color)`, ascending.
const GRADIENT_STOPS: [(u8, Rgb); 4] = [
    (10, Rgb::new(0xff, 0x00, 0x00)),  // <= 10%: red
    (25, Rgb::new(0xff, 0x66, 0x00)),  // 25%: orange
    (55, Rgb::new(0xff, 0xdc, 0x00)),  // 55%: yellow
    (100, Rgb::new(0x00, 0xff, 0x00)), // 100%: green
];

/// How the LED behaves while the device is plugged in and charging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ChargingMode {
    /// Follow the battery percentage gradient even while charging.
    Battery,
    /// Show cyan (`#00b4ff`) while charging and green (`#00ff00`) when full.
    Cyan,
}

/// Compute the RGB colour for a battery reading, scaled by `brightness` (`0..=100`).
#[must_use]
pub fn color_for_battery(info: &BatteryInfo, charging: ChargingMode, brightness: u8) -> Rgb {
    let base = match info.status {
        BatteryStatus::Error => CHARGING_ERROR,
        BatteryStatus::Full => FULL_GREEN,
        BatteryStatus::Charging | BatteryStatus::ChargingSlow if charging == ChargingMode::Cyan => {
            CHARGING_CYAN
        }
        BatteryStatus::Discharging
        | BatteryStatus::Charging
        | BatteryStatus::ChargingSlow
        | BatteryStatus::Unknown => gradient_color(effective_percentage(info)),
    };
    scale_brightness(base, brightness)
}

/// Best available charge percentage: firmware percentage when present, else a
/// representative value for the coarse [`BatteryLevel`] bucket.
#[must_use]
pub const fn effective_percentage(info: &BatteryInfo) -> u8 {
    if let Some(pct) = info.percentage {
        return if pct > 100 { 100 } else { pct };
    }
    match info.level {
        BatteryLevel::Full => 100,
        BatteryLevel::Good => 75,
        BatteryLevel::Low => 20,
        BatteryLevel::Critical => 5,
        BatteryLevel::Unknown => 50,
    }
}

/// Linearly interpolate `percent` (`0..=100`) across [`GRADIENT_STOPS`].
#[must_use]
pub fn gradient_color(percent: u8) -> Rgb {
    let clamped = percent.min(100);
    if clamped <= GRADIENT_STOPS[0].0 {
        return GRADIENT_STOPS[0].1;
    }
    for window in GRADIENT_STOPS.windows(2) {
        let (p0, c0) = window[0];
        let (p1, c1) = window[1];
        if clamped <= p1 {
            return lerp_rgb(c0, c1, clamped - p0, p1 - p0);
        }
    }
    GRADIENT_STOPS[GRADIENT_STOPS.len() - 1].1
}

fn lerp_rgb(from: Rgb, to: Rgb, num: u8, den: u8) -> Rgb {
    let (r0, g0, b0) = from.components();
    let (r1, g1, b1) = to.components();
    Rgb::new(
        lerp_channel(r0, r1, num, den),
        lerp_channel(g0, g1, num, den),
        lerp_channel(b0, b1, num, den),
    )
}

fn lerp_channel(a: u8, b: u8, num: u8, den: u8) -> u8 {
    if den == 0 {
        return b;
    }
    let a32 = u32::from(a);
    let b32 = u32::from(b);
    let num32 = u32::from(num);
    let den32 = u32::from(den);
    let result = if b32 >= a32 {
        a32 + ((b32 - a32) * num32 + den32 / 2) / den32
    } else {
        a32 - ((a32 - b32) * num32 + den32 / 2) / den32
    };
    u8::try_from(result).unwrap_or(b)
}

/// Scale each RGB component by `brightness` (`0..=100`) with rounding.
#[must_use]
pub fn scale_brightness(color: Rgb, brightness: u8) -> Rgb {
    let scale = u32::from(brightness.min(100));
    let (r, g, b) = color.components();
    let apply = |c: u8| u8::try_from((u32::from(c) * scale + 50) / 100).unwrap_or(c);
    Rgb::new(apply(r), apply(g), apply(b))
}

#[cfg(test)]
mod tests {
    use openlogi_core::color::Rgb;
    use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

    use super::{
        CHARGING_CYAN, CHARGING_ERROR, ChargingMode, FULL_GREEN, color_for_battery,
        effective_percentage, gradient_color, scale_brightness,
    };

    fn discharging(pct: Option<u8>, level: BatteryLevel) -> BatteryInfo {
        BatteryInfo {
            percentage: pct,
            level,
            status: BatteryStatus::Discharging,
        }
    }

    #[test]
    fn gradient_hits_exact_stops_and_clamps_extremes() {
        assert_eq!(gradient_color(0), Rgb::new(0xff, 0x00, 0x00));
        assert_eq!(gradient_color(10), Rgb::new(0xff, 0x00, 0x00));
        assert_eq!(gradient_color(25), Rgb::new(0xff, 0x66, 0x00));
        assert_eq!(gradient_color(55), Rgb::new(0xff, 0xdc, 0x00));
        assert_eq!(gradient_color(100), Rgb::new(0x00, 0xff, 0x00));
        assert_eq!(gradient_color(150), Rgb::new(0x00, 0xff, 0x00));
    }

    #[test]
    fn gradient_interpolates_smoothly() {
        let mid_low = gradient_color(18);
        assert_eq!(mid_low.components().0, 255);
        assert!(mid_low.components().1 > 40 && mid_low.components().1 < 70);
        assert_eq!(mid_low.components().2, 0);

        let mid_high = gradient_color(78);
        assert!(mid_high.components().0 > 110 && mid_high.components().0 < 140);
        assert!(mid_high.components().1 > 230);
        assert_eq!(mid_high.components().2, 0);
    }

    #[test]
    fn charging_modes_behave_as_configured() {
        let charging_40 = BatteryInfo {
            percentage: Some(40),
            level: BatteryLevel::Good,
            status: BatteryStatus::Charging,
        };
        assert_eq!(
            color_for_battery(&charging_40, ChargingMode::Cyan, 100),
            CHARGING_CYAN
        );
        assert_eq!(
            color_for_battery(&charging_40, ChargingMode::Battery, 100),
            gradient_color(40)
        );

        let full = BatteryInfo {
            percentage: Some(100),
            level: BatteryLevel::Full,
            status: BatteryStatus::Full,
        };
        assert_eq!(
            color_for_battery(&full, ChargingMode::Cyan, 100),
            FULL_GREEN
        );

        let error = BatteryInfo {
            percentage: Some(50),
            level: BatteryLevel::Good,
            status: BatteryStatus::Error,
        };
        assert_eq!(
            color_for_battery(&error, ChargingMode::Cyan, 100),
            CHARGING_ERROR
        );
    }

    #[test]
    fn coarse_level_fallback_works_without_percentage() {
        assert_eq!(
            effective_percentage(&discharging(None, BatteryLevel::Full)),
            100
        );
        assert_eq!(
            effective_percentage(&discharging(None, BatteryLevel::Good)),
            75
        );
        assert_eq!(
            effective_percentage(&discharging(None, BatteryLevel::Low)),
            20
        );
        assert_eq!(
            effective_percentage(&discharging(None, BatteryLevel::Critical)),
            5
        );
    }

    #[test]
    fn brightness_scales_linearly() {
        let sample = Rgb::new(200, 100, 50);
        assert_eq!(scale_brightness(sample, 100), sample);
        assert_eq!(scale_brightness(sample, 50), Rgb::new(100, 50, 25));
        assert_eq!(scale_brightness(sample, 0), Rgb::new(0, 0, 0));
    }
}
