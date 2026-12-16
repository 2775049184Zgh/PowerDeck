use std::ffi::c_void;
use std::mem::size_of;
use windows::core::w;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

use crate::core::model::{ChargingState, IconStyle};
use crate::win32::raii::{to_wide_null, OwnedBitmap, OwnedIcon};
use crate::win32::theme_dpi::get_small_icon_size;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayIconSpec {
    pub level: Option<u8>,
    pub charging: ChargingState,
    pub is_low: bool,
    pub is_sleeping: bool,
    pub style: IconStyle,
}

pub struct IconRenderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    wic_factory: IWICImagingFactory,
}

impl IconRenderer {
    pub fn new() -> windows::core::Result<Self> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let wic_factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        Ok(Self {
            d2d_factory,
            dwrite_factory,
            wic_factory,
        })
    }

    pub fn d2d_factory(&self) -> &ID2D1Factory {
        &self.d2d_factory
    }

    pub fn dwrite_factory(&self) -> &IDWriteFactory {
        &self.dwrite_factory
    }

    pub fn wic_factory(&self) -> &IWICImagingFactory {
        &self.wic_factory
    }

    /// Renders a sharp High-DPI 32bpp PBGRA tray icon via Direct2D + DirectWrite + WIC
    /// and converts it into an RAII `OwnedIcon`.
    pub fn render_tray_icon(
        &self,
        spec: &TrayIconSpec,
        dpi: u32,
        system_uses_light_theme: bool,
    ) -> windows::core::Result<OwnedIcon> {
        let size = get_small_icon_size(dpi);
        let size_f = size as f32;

        let wic_bitmap = unsafe {
            self.wic_factory.CreateBitmap(
                size,
                size,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?
        };

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };

        let target: ID2D1RenderTarget = unsafe {
            self.d2d_factory
                .CreateWicBitmapRenderTarget(&wic_bitmap, &rt_props)?
        };

        let fg_color = pick_foreground_color(spec, system_uses_light_theme);
        let charge_color = rgba(0x34, 0xC7, 0x59, if spec.is_sleeping { 0.55 } else { 1.0 });

        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            match spec.style {
                IconStyle::Number => {
                    self.draw_number_icon(&target, spec, size_f, fg_color, charge_color)?;
                }
                IconStyle::BatteryBar => {
                    self.draw_battery_bar_icon(&target, spec, size_f, fg_color, charge_color)?;
                }
            }

            target.EndDraw(None, None)?;
        }

        // Extract PBGRA pixels and build Win32 HICON.
        let stride = size * 4;
        let mut pixels = vec![0u8; (stride * size) as usize];
        unsafe {
            wic_bitmap.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
        }

        pixels_to_owned_icon(size, &pixels)
    }

    fn draw_number_icon(
        &self,
        target: &ID2D1RenderTarget,
        spec: &TrayIconSpec,
        size: f32,
        fg: D2D1_COLOR_F,
        charge_color: D2D1_COLOR_F,
    ) -> windows::core::Result<()> {
        let text = match spec.level {
            Some(lvl) => format!("{}", lvl.min(100)),
            None => "--".to_string(),
        };

        let font_size = match text.len() {
            3 => size * 0.54, // "100"
            2 => size * 0.72, // "85"
            _ => size * 0.78, // "9"
        };

        let fmt = unsafe {
            self.dwrite_factory.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("en-us"),
            )?
        };
        unsafe {
            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        }

        let brush = unsafe { target.CreateSolidColorBrush(&fg, None)? };
        let bottom_reserve = if spec.charging.is_charging() {
            (size * 0.18).max(2.5)
        } else {
            0.0
        };
        let layout_rect = D2D_RECT_F {
            left: -1.0,
            top: -0.5,
            right: size + 1.0,
            bottom: size - bottom_reserve + 0.5,
        };

        let wide = to_wide_null(&text);
        let text_slice = &wide[..wide.len().saturating_sub(1)];
        unsafe {
            target.DrawText(
                text_slice,
                &fmt,
                &layout_rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        if spec.charging.is_charging() {
            let accent = unsafe { target.CreateSolidColorBrush(&charge_color, None)? };
            let bar_h = (size * 0.13).max(2.0);
            let bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: size * 0.12,
                    top: size - bar_h - 0.5,
                    right: size * 0.88,
                    bottom: size - 0.5,
                },
                radiusX: bar_h * 0.5,
                radiusY: bar_h * 0.5,
            };
            unsafe {
                target.FillRoundedRectangle(&bar, &accent);
            }
        }
        Ok(())
    }

    fn draw_battery_bar_icon(
        &self,
        target: &ID2D1RenderTarget,
        spec: &TrayIconSpec,
        size: f32,
        fg: D2D1_COLOR_F,
        charge_color: D2D1_COLOR_F,
    ) -> windows::core::Result<()> {
        let stroke = (size * 0.08).max(1.2);
        let brush = unsafe { target.CreateSolidColorBrush(&fg, None)? };

        let body_left = size * 0.08;
        let body_top = size * 0.22;
        let body_right = size * 0.84;
        let body_bottom = size * 0.78;

        let outer = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: body_left,
                top: body_top,
                right: body_right,
                bottom: body_bottom,
            },
            radiusX: size * 0.1,
            radiusY: size * 0.1,
        };
        unsafe {
            target.DrawRoundedRectangle(&outer, &brush, stroke, None);
        }

        // Positive battery terminal cap on the right.
        let cap = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: body_right + stroke * 0.5,
                top: size * 0.38,
                right: size * 0.95,
                bottom: size * 0.62,
            },
            radiusX: 1.0,
            radiusY: 1.0,
        };
        unsafe {
            target.FillRoundedRectangle(&cap, &brush);
        }

        // Proportional battery fill.
        if let Some(level) = spec.level {
            let pad = stroke * 1.4;
            let inner_w = (body_right - body_left - pad * 2.0).max(1.0);
            let fill_w = inner_w * (level.min(100) as f32 / 100.0);
            let fill_color = if spec.charging.is_charging() {
                charge_color
            } else {
                fg
            };
            let fill_brush = unsafe { target.CreateSolidColorBrush(&fill_color, None)? };
            let fill_rect = D2D_RECT_F {
                left: body_left + pad,
                top: body_top + pad,
                right: body_left + pad + fill_w,
                bottom: body_bottom - pad,
            };
            unsafe {
                target.FillRectangle(&fill_rect, &fill_brush);
            }
        }

        // Tiny charging indicator dot/bolt above battery when charging.
        if spec.charging.is_charging() {
            let bolt_brush = unsafe { target.CreateSolidColorBrush(&charge_color, None)? };
            unsafe {
                target.DrawLine(
                    D2D_POINT_2F { x: size * 0.52, y: size * 0.04 },
                    D2D_POINT_2F { x: size * 0.42, y: size * 0.17 },
                    &bolt_brush,
                    (size * 0.1).max(1.4),
                    None,
                );
            }
        }
        Ok(())
    }
}

fn pick_foreground_color(spec: &TrayIconSpec, system_light: bool) -> D2D1_COLOR_F {
    if spec.is_sleeping {
        return rgba(0x8E, 0x8E, 0x93, 0.65);
    }
    if spec.is_low && !spec.charging.is_charging() {
        return rgba(0xFF, 0x3B, 0x30, 1.0);
    }
    if system_light {
        rgba(0x11, 0x11, 0x11, 1.0)
    } else {
        rgba(0xFF, 0xFF, 0xFF, 1.0)
    }
}

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn pixels_to_owned_icon(size: u32, pbgra: &[u8]) -> windows::core::Result<OwnedIcon> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // Top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let color_raw = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)? };
    let color_bmp = OwnedBitmap::from_raw(color_raw)
        .ok_or_else(|| windows::core::Error::from_win32())?;

    if !bits_ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(pbgra.as_ptr(), bits_ptr as *mut u8, pbgra.len());
        }
    }

    // 1bpp all-zero AND mask lets Windows honor the 32bpp alpha channel.
    let mask_raw = unsafe { CreateBitmap(size as i32, size as i32, 1, 1, None) };
    let mask_bmp = OwnedBitmap::from_raw(mask_raw)
        .ok_or_else(|| windows::core::Error::from_win32())?;

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp.raw(),
        hbmColor: color_bmp.raw(),
    };

    let raw_icon = unsafe { CreateIconIndirect(&icon_info)? };
    OwnedIcon::from_raw(raw_icon).ok_or_else(|| windows::core::Error::from_win32())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::raii::ComGuard;

    #[test]
    fn renders_valid_hicons_for_number_and_battery_bar() {
        let _com = ComGuard::init_sta();
        let renderer = IconRenderer::new().expect("IconRenderer::new should succeed");
        for style in [IconStyle::Number, IconStyle::BatteryBar] {
            for dpi in [96u32, 144u32] {
                let spec = TrayIconSpec {
                    level: Some(85),
                    charging: ChargingState::Charging,
                    is_low: false,
                    is_sleeping: false,
                    style,
                };
                let icon = renderer
                    .render_tray_icon(&spec, dpi, false)
                    .expect("render_tray_icon should succeed");
                assert!(!icon.raw().is_invalid());
            }
        }
    }
}
