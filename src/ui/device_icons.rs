use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1RenderTarget, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};

use crate::core::model::{ChargingState, DeviceCategory, DeviceInfo};

/// Draws a crisp vector icon for a wireless peripheral inside `rect` (DIP coordinates).
pub unsafe fn draw_device_icon(
    rt: &ID2D1RenderTarget,
    category: DeviceCategory,
    rect: D2D_RECT_F,
    brush: &ID2D1Brush,
) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    let stroke = (w.min(h) * 0.085).clamp(1.15, 2.0);

    match category {
        DeviceCategory::Mouse => {
            // Sleek wireless mouse body (vertical rounded capsule) + scroll wheel line.
            let mw = w * 0.56;
            let mh = h * 0.84;
            let body = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - mw * 0.5,
                    top: cy - mh * 0.5,
                    right: cx + mw * 0.5,
                    bottom: cy + mh * 0.5,
                },
                radiusX: mw * 0.46,
                radiusY: mw * 0.46,
            };
            rt.DrawRoundedRectangle(&body, brush, stroke, None);

            // Center scroll wheel tick in upper third
            rt.DrawLine(
                D2D_POINT_2F {
                    x: cx,
                    y: body.rect.top + mh * 0.18,
                },
                D2D_POINT_2F {
                    x: cx,
                    y: body.rect.top + mh * 0.40,
                },
                brush,
                stroke * 1.15,
                None,
            );
        }
        DeviceCategory::Keyboard => {
            // Rounded keyboard frame + 2 rows of crisp keycap bars + spacebar.
            let kw = w * 0.90;
            let kh = h * 0.62;
            let body = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - kw * 0.5,
                    top: cy - kh * 0.5,
                    right: cx + kw * 0.5,
                    bottom: cy + kh * 0.5,
                },
                radiusX: w * 0.12,
                radiusY: w * 0.12,
            };
            rt.DrawRoundedRectangle(&body, brush, stroke, None);

            let key_h = (kh * 0.14).max(1.2);
            let pad_x = kw * 0.13;
            let usable_w = kw - pad_x * 2.0;

            // Top row: 4 small key dots
            let row1_y = body.rect.top + kh * 0.28;
            let seg = usable_w / 4.0;
            for i in 0..4 {
                let x0 = body.rect.left + pad_x + i as f32 * seg + seg * 0.12;
                let x1 = x0 + seg * 0.72;
                rt.FillRectangle(
                    &D2D_RECT_F {
                        left: x0,
                        top: row1_y,
                        right: x1,
                        bottom: row1_y + key_h,
                    },
                    brush,
                );
            }

            // Bottom row: centered spacebar
            let row2_y = body.rect.top + kh * 0.62;
            rt.FillRectangle(
                &D2D_RECT_F {
                    left: cx - usable_w * 0.34,
                    top: row2_y,
                    right: cx + usable_w * 0.34,
                    bottom: row2_y + key_h,
                },
                brush,
            );
        }
        DeviceCategory::Headset => {
            // Clean headphones: top headband + left & right rounded earcups.
            let arch_w = w * 0.72;
            let arch_h = h * 0.52;
            let top_y = cy - h * 0.38;
            let left_x = cx - arch_w * 0.5;
            let right_x = cx + arch_w * 0.5;

            // Top band (3 clean connected segments forming an arch)
            let p0 = D2D_POINT_2F {
                x: left_x,
                y: top_y + arch_h * 0.55,
            };
            let p1 = D2D_POINT_2F {
                x: left_x + arch_w * 0.16,
                y: top_y + arch_h * 0.10,
            };
            let p2 = D2D_POINT_2F {
                x: right_x - arch_w * 0.16,
                y: top_y + arch_h * 0.10,
            };
            let p3 = D2D_POINT_2F {
                x: right_x,
                y: top_y + arch_h * 0.55,
            };
            rt.DrawLine(p0, p1, brush, stroke, None);
            rt.DrawLine(p1, p2, brush, stroke, None);
            rt.DrawLine(p2, p3, brush, stroke, None);

            // Left & right earcups
            let cup_w = w * 0.22;
            let cup_h = h * 0.42;
            let cup_top = cy - h * 0.04;
            let left_cup = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x - cup_w * 0.25,
                    top: cup_top,
                    right: left_x + cup_w * 0.75,
                    bottom: cup_top + cup_h,
                },
                radiusX: cup_w * 0.42,
                radiusY: cup_w * 0.42,
            };
            let right_cup = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: right_x - cup_w * 0.75,
                    top: cup_top,
                    right: right_x + cup_w * 0.25,
                    bottom: cup_top + cup_h,
                },
                radiusX: cup_w * 0.42,
                radiusY: cup_w * 0.42,
            };
            rt.FillRoundedRectangle(&left_cup, brush);
            rt.FillRoundedRectangle(&right_cup, brush);
        }
        DeviceCategory::Gamepad => {
            // Rounded controller pill + D-pad cross on left + 2 action dots on right.
            let gw = w * 0.88;
            let gh = h * 0.56;
            let body = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - gw * 0.5,
                    top: cy - gh * 0.5,
                    right: cx + gw * 0.5,
                    bottom: cy + gh * 0.5,
                },
                radiusX: gh * 0.45,
                radiusY: gh * 0.45,
            };
            rt.DrawRoundedRectangle(&body, brush, stroke, None);

            // D-pad on left
            let d_cx = body.rect.left + gw * 0.28;
            let d_r = gh * 0.20;
            rt.DrawLine(
                D2D_POINT_2F { x: d_cx - d_r, y: cy },
                D2D_POINT_2F { x: d_cx + d_r, y: cy },
                brush,
                stroke,
                None,
            );
            rt.DrawLine(
                D2D_POINT_2F { x: d_cx, y: cy - d_r },
                D2D_POINT_2F { x: d_cx, y: cy + d_r },
                brush,
                stroke,
                None,
            );

            // Action dots on right
            let dot_r = (stroke * 0.78).max(1.1);
            let a_cx = body.rect.right - gw * 0.26;
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: a_cx - dot_r * 1.4,
                        y: cy + dot_r * 0.9,
                    },
                    radiusX: dot_r,
                    radiusY: dot_r,
                },
                brush,
            );
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: a_cx + dot_r * 1.4,
                        y: cy - dot_r * 0.9,
                    },
                    radiusX: dot_r,
                    radiusY: dot_r,
                },
                brush,
            );
        }
        DeviceCategory::Generic => {
            // Sleek wireless battery icon.
            let bw = w * 0.78;
            let bh = h * 0.50;
            let body = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - bw * 0.54,
                    top: cy - bh * 0.5,
                    right: cx + bw * 0.40,
                    bottom: cy + bh * 0.5,
                },
                radiusX: bh * 0.24,
                radiusY: bh * 0.24,
            };
            rt.DrawRoundedRectangle(&body, brush, stroke, None);

            let cap = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: body.rect.right + stroke * 0.5,
                    top: cy - bh * 0.20,
                    right: body.rect.right + stroke * 1.8,
                    bottom: cy + bh * 0.20,
                },
                radiusX: 1.0,
                radiusY: 1.0,
            };
            rt.FillRoundedRectangle(&cap, brush);
        }
    }
}

/// Draws a crisp small lightning bolt inside `rect` for charging devices.
pub unsafe fn draw_lightning_bolt(rt: &ID2D1RenderTarget, rect: D2D_RECT_F, brush: &ID2D1Brush) {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let stroke = (w.min(h) * 0.18).clamp(1.2, 2.0);
    let p0 = D2D_POINT_2F {
        x: rect.left + w * 0.62,
        y: rect.top + h * 0.08,
    };
    let p1 = D2D_POINT_2F {
        x: rect.left + w * 0.22,
        y: rect.top + h * 0.54,
    };
    let p2 = D2D_POINT_2F {
        x: rect.left + w * 0.56,
        y: rect.top + h * 0.54,
    };
    let p3 = D2D_POINT_2F {
        x: rect.left + w * 0.36,
        y: rect.top + h * 0.94,
    };
    let p4 = D2D_POINT_2F {
        x: rect.left + w * 0.78,
        y: rect.top + h * 0.46,
    };
    rt.DrawLine(p0, p1, brush, stroke, None);
    rt.DrawLine(p1, p4, brush, stroke, None);
    rt.DrawLine(p2, p3, brush, stroke, None);
}

/// Semantic battery fill color used consistently across TaskbarWidget and FlyoutWindow.
/// Returns non-premultiplied RGBA suitable for `D2D1_COLOR_F` on both opaque and premultiplied targets.
pub fn battery_accent_color(dev: &DeviceInfo, low_threshold: u8, alpha: f32) -> D2D1_COLOR_F {
    let (r, g, b) = if dev.is_sleeping || !dev.is_connected {
        (142u8, 142u8, 147u8)
    } else if dev.charging == ChargingState::Charging || dev.charging == ChargingState::Full {
        (48u8, 209u8, 88u8) // Vibrant emerald green
    } else if dev.is_low_battery(low_threshold) {
        (255u8, 69u8, 58u8) // Vivid alert red
    } else if dev.level.unwrap_or(100) < 50 {
        (255u8, 184u8, 0u8) // Warm amber for medium-low battery
    } else {
        (48u8, 209u8, 88u8) // Healthy green for >= 50%
    };
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: alpha,
    }
}
