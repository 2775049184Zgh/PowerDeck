use crossbeam_channel::Sender;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1Factory, ID2D1RenderTarget, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, GetMonitorInfoW, MonitorFromWindow, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapCacheOnLoad,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, FindWindowW, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsWindowVisible,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, UpdateLayeredWindow, GWLP_USERDATA, HWND_TOPMOST, IDC_HAND,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::core::events::UiCommand;
use crate::core::model::{AppSnapshot, DeviceInfo};
use crate::ui::device_icons::draw_device_icon;
use crate::win32::raii::{from_wide_slice, to_wide_null, OwnedBitmap, OwnedDc};
use crate::win32::theme_dpi::{get_window_dpi, ThemeInfo};

const BAR_CLASS: &str = "PowerDeck_TaskbarWidget_Class";
const SYNC_TIMER_ID: usize = 8101;
const SYNC_INTERVAL_MS: u32 = 300;

const COL_WIDTH_DIP: f32 = 56.0;
const COL_GAP_DIP: f32 = 8.0;
const OUTER_PAD_X_DIP: f32 = 6.0;
const BAR_HEIGHT_DIP: f32 = 36.0;
const MAX_BAR_DEVICES: usize = 6;

struct BarState {
    host_hwnd: HWND,
    click_msg: u32,
    rclick_msg: u32,
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    wic_factory: IWICImagingFactory,
    ui_cmd_tx: Sender<UiCommand>,
    snapshot: Option<Arc<AppSnapshot>>,
    theme: ThemeInfo,
    dpi: u32,
    hovered: bool,
    tracking_mouse: bool,
    // Horizontal drag state along the taskbar
    mouse_down: bool,
    dragging: bool,
    drag_start_x: i32,
    drag_start_offset: i32,
    live_offset_x: i32,
    last_rect: RECT,
    last_visible: bool,
}

pub struct TaskbarWidget {
    hwnd: HWND,
}

impl TaskbarWidget {
    pub fn create(
        host_hwnd: HWND,
        click_msg: u32,
        rclick_msg: u32,
        d2d_factory: ID2D1Factory,
        dwrite_factory: IDWriteFactory,
        wic_factory: IWICImagingFactory,
        ui_cmd_tx: Sender<UiCommand>,
    ) -> windows::core::Result<Self> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let class_name = to_wide_null(BAR_CLASS);

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(bar_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_HAND)? },
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                w!("PowerDeck StatusBar"),
                WS_POPUP,
                0,
                0,
                90,
                34,
                None,
                None,
                hinstance,
                None,
            )?
        };

        let state = Box::new(BarState {
            host_hwnd,
            click_msg,
            rclick_msg,
            d2d_factory,
            dwrite_factory,
            wic_factory,
            ui_cmd_tx,
            snapshot: None,
            theme: ThemeInfo::default(),
            dpi: 96,
            hovered: false,
            tracking_mouse: false,
            mouse_down: false,
            dragging: false,
            drag_start_x: 0,
            drag_start_offset: 0,
            live_offset_x: 0,
            last_rect: RECT::default(),
            last_visible: false,
        });

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            let _ = SetTimer(hwnd, SYNC_TIMER_ID, SYNC_INTERVAL_MS, None);
        }

        Ok(Self { hwnd })
    }

    pub fn update(&self, snapshot: Arc<AppSnapshot>, theme: ThemeInfo) {
        if let Some(st) = get_state_mut(self.hwnd) {
            if !st.dragging {
                st.live_offset_x = snapshot.taskbar_offset_x;
            }
            st.snapshot = Some(snapshot);
            st.theme = theme;
            sync_position_and_render(self.hwnd, st, true);
        }
    }

    pub fn get_rect(&self) -> Option<RECT> {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rc) }.is_ok()
            && rc.right > rc.left
            && rc.bottom > rc.top
        {
            Some(rc)
        } else {
            None
        }
    }

    pub fn destroy(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn get_state_mut(hwnd: HWND) -> Option<&'static mut BarState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut BarState;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

unsafe extern "system" fn bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            if wparam.0 == SYNC_TIMER_ID {
                if let Some(st) = get_state_mut(hwnd) {
                    sync_position_and_render(hwnd, st, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(st) = get_state_mut(hwnd) {
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme).is_ok() {
                        st.tracking_mouse = true;
                    }
                }
                if !st.hovered {
                    st.hovered = true;
                    sync_position_and_render(hwnd, st, true);
                }

                if st.mouse_down {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let dx = pt.x - st.drag_start_x;
                    if !st.dragging && dx.abs() >= 6 {
                        st.dragging = true;
                    }
                    if st.dragging {
                        st.live_offset_x = st.drag_start_offset + dx;
                        sync_position_and_render(hwnd, st, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(st) = get_state_mut(hwnd) {
                st.tracking_mouse = false;
                if st.hovered {
                    st.hovered = false;
                    sync_position_and_render(hwnd, st, true);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(st) = get_state_mut(hwnd) {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                st.mouse_down = true;
                st.dragging = false;
                st.drag_start_x = pt.x;
                st.drag_start_offset = st.live_offset_x;
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(st) = get_state_mut(hwnd) {
                if st.mouse_down {
                    let _ = ReleaseCapture();
                    st.mouse_down = false;
                    if st.dragging {
                        st.dragging = false;
                        let _ = st
                            .ui_cmd_tx
                            .send(UiCommand::SetTaskbarOffsetX(st.live_offset_x));
                    } else {
                        let _ = PostMessageW(st.host_hwnd, st.click_msg, WPARAM(0), LPARAM(0));
                    }
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(st) = get_state_mut(hwnd) {
                let _ = PostMessageW(st.host_hwnd, st.rclick_msg, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, SYNC_TIMER_ID);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BarState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn pick_bar_devices(snap: &AppSnapshot) -> Vec<&DeviceInfo> {
    if snap.taskbar_show_all {
        snap.visible_devices()
            .into_iter()
            .filter(|d| d.is_connected || d.is_sleeping)
            .take(MAX_BAR_DEVICES)
            .collect()
    } else {
        snap.select_aggregate_device()
            .filter(|d| d.is_connected || d.is_sleeping)
            .into_iter()
            .collect()
    }
}

fn sync_position_and_render(hwnd: HWND, st: &mut BarState, force_render: bool) {
    let enabled = st
        .snapshot
        .as_ref()
        .map(|s| s.taskbar_bar_enabled)
        .unwrap_or(true);
    if !enabled {
        if st.last_visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            st.last_visible = false;
        }
        return;
    }

    let Ok(tray_hwnd) = (unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }) else {
        return;
    };
    if tray_hwnd.is_invalid() || !unsafe { IsWindowVisible(tray_hwnd).as_bool() } {
        if st.last_visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            st.last_visible = false;
        }
        return;
    }

    let mut tb_rect = RECT::default();
    if unsafe { GetWindowRect(tray_hwnd, &mut tb_rect) }.is_err() {
        return;
    }

    // Detect fullscreen app or auto-hidden taskbar on the primary monitor.
    let monitor = unsafe { MonitorFromWindow(tray_hwnd, MONITOR_DEFAULTTOPRIMARY) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mon_rect = if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        mi.rcMonitor
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    };

    let taskbar_hidden = tb_rect.top >= mon_rect.bottom - 2 || tb_rect.bottom <= mon_rect.top + 2;
    if taskbar_hidden || is_fullscreen_app_active(mon_rect, hwnd, st.host_hwnd) {
        if st.last_visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            st.last_visible = false;
        }
        return;
    }

    let dpi = get_window_dpi(tray_hwnd);
    let dpi_changed = dpi != st.dpi;
    st.dpi = dpi;
    let scale = dpi as f32 / 96.0;

    let item_count = st
        .snapshot
        .as_ref()
        .map(|s| pick_bar_devices(s).len().max(1))
        .unwrap_or(1);
    let col_count = (item_count + 1) / 2;
    let width_dip = OUTER_PAD_X_DIP * 2.0
        + col_count as f32 * COL_WIDTH_DIP
        + (col_count.saturating_sub(1)) as f32 * COL_GAP_DIP;
    let tb_h_px = (tb_rect.bottom - tb_rect.top).max(24);
    let height_dip = BAR_HEIGHT_DIP.min((tb_h_px as f32 / scale) - 2.0).max(28.0);

    let width_px = (width_dip * scale).round() as i32;
    let height_px = (height_dip * scale).round() as i32;

    // Anchor immediately to the left of TrayNotifyWnd (notification area + `^` chevron).
    let notify_hwnd = unsafe {
        FindWindowExW(tray_hwnd, None, w!("TrayNotifyWnd"), PCWSTR::null()).unwrap_or_default()
    };
    let mut notify_rect = RECT::default();
    let anchor_right = if !notify_hwnd.is_invalid()
        && unsafe { GetWindowRect(notify_hwnd, &mut notify_rect) }.is_ok()
        && notify_rect.left > tb_rect.left
    {
        notify_rect.left
    } else {
        tb_rect.right - (180.0 * scale) as i32
    };

    let gap_px = (8.0 * scale).round() as i32;
    let base_x = anchor_right - width_px - gap_px;
    let min_x = tb_rect.left + (8.0 * scale).round() as i32;
    let max_x = (anchor_right - width_px - (2.0 * scale).round() as i32).max(min_x);
    let x = (base_x + st.live_offset_x).clamp(min_x, max_x);
    let y = tb_rect.top + (tb_h_px - height_px) / 2;

    let new_rect = RECT {
        left: x,
        top: y,
        right: x + width_px,
        bottom: y + height_px,
    };
    let size_changed = (new_rect.right - new_rect.left) != (st.last_rect.right - st.last_rect.left)
        || (new_rect.bottom - new_rect.top) != (st.last_rect.bottom - st.last_rect.top);
    let pos_changed = new_rect.left != st.last_rect.left || new_rect.top != st.last_rect.top;

    if force_render || size_changed || dpi_changed || !st.last_visible {
        let _ = render_layered_bar(hwnd, st, new_rect, width_dip, height_dip);
        st.last_rect = new_rect;
    } else if pos_changed {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                width_px,
                height_px,
                SWP_NOACTIVATE,
            );
        }
        st.last_rect = new_rect;
    }

    if !st.last_visible {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                width_px,
                height_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        st.last_visible = true;
    } else {
        // Gently keep above Shell_TrayWnd when taskbar itself gets clicked.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
}

fn is_fullscreen_app_active(mon_rect: RECT, bar_hwnd: HWND, host_hwnd: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || fg == bar_hwnd || fg == host_hwnd {
        return false;
    }
    let mut cls_buf = [0u16; 64];
    let len = unsafe { GetClassNameW(fg, &mut cls_buf) as usize };
    let cls = from_wide_slice(&cls_buf[..len]);
    if matches!(
        cls.as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "NotifyIconOverflowWindow"
            | "PowerDeck_FlyoutWindow_Class"
            | "PowerDeck_ProbeWizard_Class"
            | "PowerDeck_RenameDialog_Class"
            | "#32768"
    ) {
        return false;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(fg, &mut rc) }.is_err() {
        return false;
    }
    rc.left <= mon_rect.left
        && rc.top <= mon_rect.top
        && rc.right >= mon_rect.right
        && rc.bottom >= mon_rect.bottom
}

fn render_layered_bar(
    hwnd: HWND,
    st: &BarState,
    rect: RECT,
    width_dip: f32,
    height_dip: f32,
) -> windows::core::Result<()> {
    let width_px = (rect.right - rect.left).max(1) as u32;
    let height_px = (rect.bottom - rect.top).max(1) as u32;

    let wic_bitmap = unsafe {
        st.wic_factory.CreateBitmap(
            width_px,
            height_px,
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
        dpiX: st.dpi as f32,
        dpiY: st.dpi as f32,
        ..Default::default()
    };

    let rt: ID2D1RenderTarget = unsafe {
        st.d2d_factory
            .CreateWicBitmapRenderTarget(&wic_bitmap, &rt_props)?
    };

    let light_tb = st.theme.system_uses_light_theme;

    // Native Windows taskbar style: completely transparent at rest, subtle hover pill only.
    let pill_bg = if !st.hovered {
        D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
    } else if light_tb {
        D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.06 }
    } else {
        D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }
    };

    let fg_main = if light_tb {
        D2D1_COLOR_F { r: 0.07, g: 0.07, b: 0.09, a: 0.96 }
    } else {
        D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.96 }
    };
    let fg_sleep = if light_tb {
        D2D1_COLOR_F { r: 0.35, g: 0.36, b: 0.40, a: 0.65 }
    } else {
        D2D1_COLOR_F { r: 0.72, g: 0.73, b: 0.77, a: 0.58 }
    };
    let fg_charge = if light_tb {
        D2D1_COLOR_F { r: 16.0 / 255.0, g: 138.0 / 255.0, b: 56.0 / 255.0, a: 0.98 }
    } else {
        D2D1_COLOR_F { r: 64.0 / 255.0, g: 214.0 / 255.0, b: 104.0 / 255.0, a: 0.98 }
    };
    let fg_low = D2D1_COLOR_F {
        r: 1.0,
        g: 69.0 / 255.0,
        b: 58.0 / 255.0,
        a: 0.98,
    };

    let two_rows = st
        .snapshot
        .as_ref()
        .map(|s| pick_bar_devices(s).len() >= 2)
        .unwrap_or(false);
    let font_size = if two_rows { 10.5 } else { 12.0 };
    let fmt_pct = unsafe {
        st.dwrite_factory.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_size,
            w!("en-us"),
        )?
    };
    unsafe {
        fmt_pct.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        fmt_pct.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt_pct.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    }

    unsafe {
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));

        if st.hovered {
            let brush_bg = rt.CreateSolidColorBrush(&pill_bg, None)?;
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.5,
                    top: 0.5,
                    right: width_dip - 0.5,
                    bottom: height_dip - 0.5,
                },
                radiusX: 5.0,
                radiusY: 5.0,
            };
            rt.FillRoundedRectangle(&pill, &brush_bg);
        }

        let brush_fg = rt.CreateSolidColorBrush(&fg_main, None)?;
        let brush_sleep = rt.CreateSolidColorBrush(&fg_sleep, None)?;
        let brush_charge = rt.CreateSolidColorBrush(&fg_charge, None)?;
        let brush_low = rt.CreateSolidColorBrush(&fg_low, None)?;

        let threshold = st
            .snapshot
            .as_ref()
            .map(|s| s.low_battery_threshold)
            .unwrap_or(20);
        let devices: Vec<&DeviceInfo> = st
            .snapshot
            .as_ref()
            .map(|s| pick_bar_devices(s))
            .unwrap_or_default();

        if devices.is_empty() {
            let icon_size = 16.0;
            let icon_rect = D2D_RECT_F {
                left: OUTER_PAD_X_DIP,
                top: (height_dip - icon_size) * 0.5,
                right: OUTER_PAD_X_DIP + icon_size,
                bottom: (height_dip + icon_size) * 0.5,
            };
            let brush_ref: ID2D1Brush = brush_sleep.cast()?;
            draw_device_icon(
                &rt,
                crate::core::model::DeviceCategory::Generic,
                icon_rect,
                &brush_ref,
            );
            let txt = to_wide_null("--%");
            rt.DrawText(
                &txt[..txt.len() - 1],
                &fmt_pct,
                &D2D_RECT_F {
                    left: OUTER_PAD_X_DIP + icon_size + 5.0,
                    top: 0.0,
                    right: width_dip - 2.0,
                    bottom: height_dip,
                },
                &brush_sleep,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        } else {
            let single_row_mode = devices.len() == 1;
            let row_h = if single_row_mode {
                height_dip
            } else {
                height_dip * 0.5
            };
            let icon_size = if single_row_mode { 15.0 } else { 12.5 };

            for (idx, dev) in devices.iter().enumerate() {
                // 2 rows per column: col = idx / 2, row = idx % 2
                let col = idx / 2;
                let row = if single_row_mode { 0 } else { idx % 2 };
                let col_left = OUTER_PAD_X_DIP + col as f32 * (COL_WIDTH_DIP + COL_GAP_DIP);
                let row_top = row as f32 * row_h;

                let sleeping = dev.is_sleeping || !dev.is_connected;
                let low = dev.is_low_battery(threshold);
                let brush_solid = if sleeping {
                    &brush_sleep
                } else if dev.charging.is_charging() {
                    &brush_charge
                } else if low {
                    &brush_low
                } else {
                    &brush_fg
                };
                let icon_brush: ID2D1Brush = brush_solid.cast()?;

                // Element 1: crisp device-type icon (Mouse / Keyboard / Headset / Gamepad / Generic)
                let icon_top = row_top + (row_h - icon_size) * 0.5;
                let icon_rect = D2D_RECT_F {
                    left: col_left,
                    top: icon_top,
                    right: col_left + icon_size,
                    bottom: icon_top + icon_size,
                };
                draw_device_icon(&rt, dev.category(), icon_rect, &icon_brush);

                // Element 2: clean vertically centered battery percentage text
                let pct_text = dev
                    .level
                    .map(|l| format!("{l}%"))
                    .unwrap_or_else(|| "--%".into());
                let txt_wide = to_wide_null(&pct_text);
                rt.DrawText(
                    &txt_wide[..txt_wide.len() - 1],
                    &fmt_pct,
                    &D2D_RECT_F {
                        left: col_left + icon_size + 4.0,
                        top: row_top - 0.5,
                        right: col_left + COL_WIDTH_DIP,
                        bottom: row_top + row_h + 0.5,
                    },
                    brush_solid,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }

        rt.EndDraw(None, None)?;
    }

    // Copy WIC PBGRA buffer into a 32bpp DIB and commit atomically via UpdateLayeredWindow.
    let stride = width_px * 4;
    let mut pixels = vec![0u8; (stride * height_px) as usize];
    unsafe {
        wic_bitmap.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width_px as i32,
            biHeight: -(height_px as i32), // Top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mem_dc_raw = unsafe { CreateCompatibleDC(None) };
    let mem_dc = OwnedDc::from_raw(mem_dc_raw).ok_or_else(windows::core::Error::from_win32)?;
    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let dib_raw =
        unsafe { CreateDIBSection(mem_dc.raw(), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)? };
    let dib = OwnedBitmap::from_raw(dib_raw).ok_or_else(windows::core::Error::from_win32)?;

    if !bits_ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr as *mut u8, pixels.len());
        }
    }

    let prev = unsafe { SelectObject(mem_dc.raw(), dib.raw()) };
    let pt_dst = POINT {
        x: rect.left,
        y: rect.top,
    };
    let size = SIZE {
        cx: width_px as i32,
        cy: height_px as i32,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    let res = unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&size),
            mem_dc.raw(),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    };
    unsafe {
        SelectObject(mem_dc.raw(), prev);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::icon_renderer::IconRenderer;
    use crate::win32::raii::ComGuard;

    #[test]
    fn taskbar_widget_renders_layered_pbgra_without_error() {
        let _com = ComGuard::init_sta();
        let renderer = IconRenderer::new().expect("IconRenderer::new");
        let (tx, _rx) = crossbeam_channel::unbounded();
        let widget = TaskbarWidget::create(
            HWND::default(),
            0,
            0,
            renderer.d2d_factory().clone(),
            renderer.dwrite_factory().clone(),
            renderer.wic_factory().clone(),
            tx,
        )
        .expect("TaskbarWidget::create");

        let st = get_state_mut(widget.hwnd).expect("BarState");
        let rect = RECT {
            left: 100,
            top: 100,
            right: 192,
            bottom: 134,
        };
        render_layered_bar(widget.hwnd, st, rect, 92.0, 34.0)
            .expect("render_layered_bar should succeed");
        widget.destroy();
    }
}
