//! Pure-Rust RGBA battery icon renderer for macOS menu bar and Windows tray.
//!
//! Draws a crisp rounded battery outline with an inner coloured fill matching
//! the mouse's live RGB colour, plus a tiny lightning bolt when charging or a
//! muted outline when the device is offline. Zero external image-decoding
//! dependencies.

use openlogi_core::color::Rgb;
use tray_icon::Icon;

/// Rendered icon dimensions in pixels (36x36 gives sharp 18pt @2x on macOS
/// Retina displays and clean scaling in the Windows notification area).
const SIZE: usize = 36;

/// Render a dynamic RGBA tray icon reflecting charge percentage, live RGB
/// colour, charging state, and online/offline status.
pub fn render_battery_icon(
    percentage: Option<u8>,
    fill_color: Option<Rgb>,
    charging: bool,
    online: bool,
) -> BadIconResult {
    let mut buf = vec![0u8; SIZE * SIZE * 4];

    // Outline colour: crisp light grey/white on dark or light bars with a subtle
    // dark halo so it stays legible on both light and dark macOS/Windows bars.
    let outline: [u8; 4] = if online {
        [0xf2, 0xf2, 0xf2, 0xff]
    } else {
        [0x9a, 0x9a, 0x9a, 0xbb]
    };
    let halo: [u8; 4] = if online {
        [0x18, 0x18, 0x18, 0xaa]
    } else {
        [0x18, 0x18, 0x18, 0x55]
    };

    // Battery body rectangle (horizontal battery, centered vertically):
    // Body: x in 2..30, y in 9..27; positive terminal nub: x in 31..34, y in 14..22.
    let bx0 = 2usize;
    let bx1 = 30usize;
    let by0 = 9usize;
    let by1 = 27usize;

    // 1. Subtle 1px outer halo around body for legibility on light backgrounds.
    draw_rect_border(&mut buf, bx0 - 1, by0 - 1, bx1 + 1, by1 + 1, 1, halo);
    draw_rect_fill(&mut buf, bx1 + 1, 13, 35, 23, halo);

    // 2. Dark interior backdrop so coloured fill pops even at low brightness.
    draw_rect_fill(
        &mut buf,
        bx0 + 2,
        by0 + 2,
        bx1 - 2,
        by1 - 2,
        [0x14, 0x14, 0x14, 0xcc],
    );

    // 3. Battery border (2px stroke) + right terminal nub.
    draw_rect_border(&mut buf, bx0, by0, bx1, by1, 2, outline);
    draw_rect_fill(&mut buf, bx1 + 1, 14, 34, 22, outline);

    // 4. Inner fill bar proportional to percentage, tinted with the live RGB colour.
    if online {
        let pct = percentage.unwrap_or(50).min(100);
        let (r, g, b) = fill_color
            .unwrap_or(Rgb::new(0x00, 0xff, 0x00))
            .components();
        // Keep tray icon vibrant even if mouse LED brightness is turned down low.
        let (r, g, b) = boost_visibility(r, g, b);
        let inner_x0 = bx0 + 4;
        let inner_x1 = bx1 - 4;
        let inner_y0 = by0 + 4;
        let inner_y1 = by1 - 4;
        let max_w = inner_x1 - inner_x0;
        let fill_w = (max_w * usize::from(pct) + 50) / 100;
        if fill_w > 0 {
            draw_rect_fill(
                &mut buf,
                inner_x0,
                inner_y0,
                inner_x0 + fill_w,
                inner_y1,
                [r, g, b, 0xff],
            );
        }
    }

    // 5. Charging lightning bolt centered inside the battery.
    if online && charging {
        draw_bolt(&mut buf, [0xff, 0xff, 0xff, 0xff], [0x10, 0x10, 0x10, 0xdd]);
    }

    Icon::from_rgba(
        buf,
        u32::try_from(SIZE).unwrap_or(36),
        u32::try_from(SIZE).unwrap_or(36),
    )
}

/// Ensure a dimmed LED colour (e.g. brightness 20% or 0%) still reads clearly
/// as a hue in the small tray icon.
fn boost_visibility(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let peak = r.max(g).max(b);
    if peak == 0 {
        return (0x88, 0x88, 0x88);
    }
    if peak >= 200 {
        return (r, g, b);
    }
    let scale = 235u32;
    let peak32 = u32::from(peak);
    let lift = |c: u8| u8::try_from((u32::from(c) * scale / peak32).min(255)).unwrap_or(c);
    (lift(r), lift(g), lift(b))
}

fn put_pixel(buf: &mut [u8], x: usize, y: usize, rgba: [u8; 4]) {
    if x >= SIZE || y >= SIZE {
        return;
    }
    let idx = (y * SIZE + x) * 4;
    buf[idx..idx + 4].copy_from_slice(&rgba);
}

fn draw_rect_fill(buf: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, rgba: [u8; 4]) {
    for y in y0..y1 {
        for x in x0..x1 {
            put_pixel(buf, x, y, rgba);
        }
    }
}

fn draw_rect_border(
    buf: &mut [u8],
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    stroke: usize,
    rgba: [u8; 4],
) {
    for y in y0..y1 {
        for x in x0..x1 {
            let on_edge =
                x < x0 + stroke || x + stroke >= x1 || y < y0 + stroke || y + stroke >= y1;
            if on_edge {
                put_pixel(buf, x, y, rgba);
            }
        }
    }
}

fn draw_bolt(buf: &mut [u8], fg: [u8; 4], outline: [u8; 4]) {
    // Simple crisp 10x14 lightning bolt centered around x=16, y=18.
    const PIXELS: &[(usize, usize)] = &[
        (17, 11),
        (18, 11),
        (16, 12),
        (17, 12),
        (15, 13),
        (16, 13),
        (14, 14),
        (15, 14),
        (13, 15),
        (14, 15),
        (12, 16),
        (13, 16),
        (14, 16),
        (15, 16),
        (16, 16),
        (17, 16),
        (18, 16),
        (19, 16),
        (13, 17),
        (14, 17),
        (15, 17),
        (16, 17),
        (17, 17),
        (18, 17),
        (19, 17),
        (20, 17),
        (17, 18),
        (18, 18),
        (16, 19),
        (17, 19),
        (15, 20),
        (16, 20),
        (14, 21),
        (15, 21),
        (13, 22),
        (14, 22),
        (12, 23),
        (13, 23),
    ];

    for &(x, y) in PIXELS {
        for dy in [0isize, -1, 1] {
            for dx in [0isize, -1, 1] {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if let (Some(nx), Some(ny)) = (x.checked_add_signed(dx), y.checked_add_signed(dy)) {
                    put_pixel(buf, nx, ny, outline);
                }
            }
        }
    }
    for &(x, y) in PIXELS {
        put_pixel(buf, x, y, fg);
    }
}

/// Alias for `tray_icon::BadIcon` result used by callers.
pub type BadIconResult = Result<Icon, tray_icon::BadIcon>;

#[cfg(test)]
mod tests {
    use openlogi_core::color::Rgb;

    use super::render_battery_icon;

    #[test]
    fn renders_valid_icons_for_all_states() {
        assert!(render_battery_icon(Some(100), Some(Rgb::new(0, 255, 0)), false, true).is_ok());
        assert!(render_battery_icon(Some(42), Some(Rgb::new(255, 140, 0)), true, true).is_ok());
        assert!(render_battery_icon(None, None, false, false).is_ok());
    }
}
