use crossbeam_channel::Sender;
use std::mem::size_of;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, UpdateWindow,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_QUALITY, FF_SWISS, HDC, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowTextW, KillTimer,
    LoadCursorW, RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TrackPopupMenuEx, TranslateMessage, BS_DEFPUSHBUTTON, BS_PUSHBUTTON,
    CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MF_CHECKED,
    MF_POPUP, MF_STRING, MF_UNCHECKED, MSG, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, TPM_LEFTALIGN,
    TPM_RETURNCMD, TPM_TOPALIGN, WA_INACTIVE, WM_ACTIVATE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETFONT,
    WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::core::events::UiCommand;
use crate::core::model::{AppSnapshot, DeviceCategory, DeviceId, DeviceInfo};
use crate::ui::device_icons::{battery_accent_color, draw_device_icon, draw_lightning_bolt};
use crate::win32::power_session::trim_process_working_set;
use crate::win32::raii::{from_wide_slice, to_wide_null, OwnedBitmap, OwnedDc, OwnedFont, OwnedMenu};
use crate::win32::theme_dpi::{
    apply_flyout_dwm_style, apply_window_dark_mode, get_monitor_dpi_at_point, get_window_dpi,
    set_preferred_menu_theme, ThemeInfo,
};

const FLYOUT_CLASS: &str = "PowerDeck_FlyoutWindow_Class";
const RENAME_CLASS: &str = "PowerDeck_RenameDialog_Class";
const RELEASE_D2D_TIMER_ID: usize = 9001;
const RELEASE_D2D_DELAY_MS: u32 = 5000;

const CARD_WIDTH_DIP: f32 = 368.0;
const HEADER_H_DIP: f32 = 50.0;
const ROW_H_DIP: f32 = 82.0;
const FOOTER_H_DIP: f32 = 30.0;
const PADDING_DIP: f32 = 14.0;
const MAX_VISIBLE_ROWS: usize = 5;

const IDM_ROW_RENAME: u32 = 4001;
const IDM_ROW_PIN: u32 = 4002;
const IDM_ROW_HIDE: u32 = 4003;
const IDM_CAT_AUTO: u32 = 4010;
const IDM_CAT_MOUSE: u32 = 4011;
const IDM_CAT_KEYBOARD: u32 = 4012;
const IDM_CAT_HEADSET: u32 = 4013;
const IDM_CAT_GAMEPAD: u32 = 4014;
const IDM_CAT_GENERIC: u32 = 4015;

struct FlyoutState {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    render_target: Option<ID2D1DCRenderTarget>,
    ui_cmd_tx: Sender<UiCommand>,
    snapshot: Option<Arc<AppSnapshot>>,
    theme: ThemeInfo,
    dpi: u32,
    hover_row: Option<usize>,
    hover_refresh: bool,
    scroll_offset: f32,
    modal_open: bool,
    last_shown_at: Option<Instant>,
    last_hidden_at: Option<Instant>,
}

pub struct FlyoutWindow {
    hwnd: HWND,
}

impl FlyoutWindow {
    pub fn create(
        d2d_factory: ID2D1Factory,
        dwrite_factory: IDWriteFactory,
        ui_cmd_tx: Sender<UiCommand>,
    ) -> windows::core::Result<Self> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let class_name = to_wide_null(FLYOUT_CLASS);

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(flyout_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }

        let state = Box::new(FlyoutState {
            d2d_factory,
            dwrite_factory,
            render_target: None,
            ui_cmd_tx,
            snapshot: None,
            theme: ThemeInfo::default(),
            dpi: 96,
            hover_row: None,
            hover_refresh: false,
            scroll_offset: 0.0,
            modal_open: false,
            last_shown_at: None,
            last_hidden_at: None,
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PCWSTR(class_name.as_ptr()),
                w!("PowerDeck"),
                WS_POPUP,
                0,
                0,
                340,
                200,
                None,
                None,
                hinstance,
                None,
            )?
        };

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }

        Ok(Self { hwnd })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn update_data(&self, snapshot: Arc<AppSnapshot>, theme: ThemeInfo) {
        if let Some(st) = get_state_mut(self.hwnd) {
            st.snapshot = Some(snapshot);
            st.theme = theme;
            if self.is_visible() {
                apply_flyout_dwm_style(self.hwnd, !theme.apps_use_light_theme);
                unsafe {
                    let _ = InvalidateRect(self.hwnd, None, false);
                }
            }
        }
    }

    pub fn toggle_at(&self, anchor_rect: Option<RECT>, snapshot: Arc<AppSnapshot>, theme: ThemeInfo) {
        if self.is_visible() {
            self.hide();
            return;
        }
        // Debounce: if the flyout was just auto-hidden by clicking the tray icon itself, don't immediately re-open.
        if let Some(st) = get_state_mut(self.hwnd) {
            if let Some(hidden_at) = st.last_hidden_at {
                if hidden_at.elapsed() < Duration::from_millis(250) {
                    return;
                }
            }
        }
        self.show_at(anchor_rect, snapshot, theme);
    }

    pub fn show_at(&self, anchor_rect: Option<RECT>, snapshot: Arc<AppSnapshot>, theme: ThemeInfo) {
        let anchor_pt = match anchor_rect {
            Some(r) => POINT {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            },
            None => {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                pt
            }
        };

        let dpi = get_monitor_dpi_at_point(anchor_pt);
        let scale = dpi as f32 / 96.0;
        let row_count = snapshot.visible_devices().len().max(1).min(MAX_VISIBLE_ROWS);
        let height_dip = HEADER_H_DIP + (row_count as f32 * ROW_H_DIP) + FOOTER_H_DIP + 4.0;
        let width_px = (CARD_WIDTH_DIP * scale).round() as i32;
        let height_px = (height_dip * scale).round() as i32;

        let monitor = unsafe { MonitorFromPoint(anchor_pt, MONITOR_DEFAULTTOPRIMARY) };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        };

        let margin = (10.0 * scale).round() as i32;
        let mut x = anchor_pt.x - width_px / 2;
        let mut y = match anchor_rect {
            Some(r) if r.top >= work.bottom - 10 => work.bottom - height_px - margin, // bottom taskbar
            Some(r) if r.bottom <= work.top + 10 => work.top + margin,               // top taskbar
            _ => anchor_pt.y - height_px - margin,
        };

        // Clamp within work area for left/right/multi-monitor taskbars.
        x = x.clamp(work.left + margin, (work.right - width_px - margin).max(work.left));
        y = y.clamp(work.top + margin, (work.bottom - height_px - margin).max(work.top));

        if let Some(st) = get_state_mut(self.hwnd) {
            st.snapshot = Some(snapshot);
            st.theme = theme;
            st.dpi = dpi;
            st.scroll_offset = 0.0;
            st.hover_row = None;
            st.hover_refresh = false;
            st.render_target = None; // Rebuild render target cleanly for current size/DPI
            st.last_shown_at = Some(Instant::now());
        }

        unsafe {
            let _ = KillTimer(self.hwnd, RELEASE_D2D_TIMER_ID);
        }
        apply_flyout_dwm_style(self.hwnd, !theme.apps_use_light_theme);

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                width_px,
                height_px,
                SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(self.hwnd, None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }

    pub fn hide(&self) {
        if let Some(st) = get_state_mut(self.hwnd) {
            st.last_hidden_at = Some(Instant::now());
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = SetTimer(self.hwnd, RELEASE_D2D_TIMER_ID, RELEASE_D2D_DELAY_MS, None);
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

fn get_state_mut(hwnd: HWND) -> Option<&'static mut FlyoutState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut FlyoutState;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

unsafe extern "system" fn flyout_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ACTIVATE => {
            let low = (wparam.0 & 0xFFFF) as u32;
            if low == WA_INACTIVE {
                if let Some(st) = get_state_mut(hwnd) {
                    // Ignore transient focus flicker while Explorer's overflow popup finishes dismissing.
                    let just_shown = st
                        .last_shown_at
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(200));
                    if just_shown {
                        let _ = SetForegroundWindow(hwnd);
                        return LRESULT(0);
                    }
                    if !st.modal_open {
                        st.last_hidden_at = Some(Instant::now());
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = SetTimer(hwnd, RELEASE_D2D_TIMER_ID, RELEASE_D2D_DELAY_MS, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            if wparam.0 == RELEASE_D2D_TIMER_ID {
                let _ = KillTimer(hwnd, RELEASE_D2D_TIMER_ID);
                if let Some(st) = get_state_mut(hwnd) {
                    st.render_target = None;
                }
                trim_process_working_set();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = SetTimer(hwnd, RELEASE_D2D_TIMER_ID, RELEASE_D2D_DELAY_MS, None);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if let Some(st) = get_state_mut(hwnd) {
                let (x_dip, y_dip) = lparam_to_dip(hwnd, lparam);
                let new_refresh = is_in_refresh_button(x_dip, y_dip);
                let new_row = hit_test_row(st, y_dip);
                if new_refresh != st.hover_refresh || new_row != st.hover_row {
                    st.hover_refresh = new_refresh;
                    st.hover_row = new_row;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(st) = get_state_mut(hwnd) {
                let delta = ((wparam.0 >> 16) as i16) as f32;
                let total_rows = st
                    .snapshot
                    .as_ref()
                    .map(|s| s.visible_devices().len())
                    .unwrap_or(0);
                let max_scroll = ((total_rows.saturating_sub(MAX_VISIBLE_ROWS)) as f32) * ROW_H_DIP;
                st.scroll_offset = (st.scroll_offset - delta * 0.35).clamp(0.0, max_scroll.max(0.0));
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(st) = get_state_mut(hwnd) {
                let (x_dip, y_dip) = lparam_to_dip(hwnd, lparam);
                if is_in_refresh_button(x_dip, y_dip) {
                    let _ = st.ui_cmd_tx.send(UiCommand::RefreshNow);
                } else if let Some(row_idx) = hit_test_row(st, y_dip) {
                    if let Some(ref snap) = st.snapshot {
                        if let Some(dev) = snap.visible_devices().get(row_idx) {
                            let next_pin = if snap.pinned_device_id.as_ref() == Some(&dev.id) {
                                None
                            } else {
                                Some(dev.id.clone())
                            };
                            let _ = st.ui_cmd_tx.send(UiCommand::SetPinnedDevice(next_pin));
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(st) = get_state_mut(hwnd) {
                let (_, y_dip) = lparam_to_dip(hwnd, lparam);
                if let Some(row_idx) = hit_test_row(st, y_dip) {
                    let target = st.snapshot.as_ref().and_then(|snap| {
                        let dev = snap.visible_devices().get(row_idx).copied()?;
                        let is_pinned = snap.pinned_device_id.as_ref() == Some(&dev.id);
                        Some((
                            dev.id.clone(),
                            dev.display_name().to_string(),
                            is_pinned,
                            dev.category_override,
                        ))
                    });
                    if let Some((dev_id, cur_name, is_pinned, cat_override)) = target {
                        handle_row_context_menu(hwnd, st, dev_id, &cur_name, is_pinned, cat_override);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let paint_dc = BeginPaint(hwnd, &mut ps);
            if let Some(st) = get_state_mut(hwnd) {
                paint_flyout(hwnd, paint_dc, st);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn lparam_to_dip(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = get_window_dpi(hwnd) as f32 / 96.0;
    (x_px / scale, y_px / scale)
}

fn is_in_refresh_button(x_dip: f32, y_dip: f32) -> bool {
    x_dip >= CARD_WIDTH_DIP - 74.0 && x_dip <= CARD_WIDTH_DIP - 14.0 && y_dip >= 11.0 && y_dip <= 37.0
}

fn hit_test_row(st: &FlyoutState, y_dip: f32) -> Option<usize> {
    if y_dip < HEADER_H_DIP {
        return None;
    }
    let snap = st.snapshot.as_ref()?;
    let count = snap.visible_devices().len();
    if count == 0 {
        return None;
    }
    let idx = ((y_dip - HEADER_H_DIP + st.scroll_offset) / ROW_H_DIP).floor() as isize;
    if idx >= 0 && (idx as usize) < count {
        Some(idx as usize)
    } else {
        None
    }
}

fn handle_row_context_menu(
    hwnd: HWND,
    st: &mut FlyoutState,
    dev_id: DeviceId,
    current_name: &str,
    is_pinned: bool,
    cat_override: Option<DeviceCategory>,
) {
    st.modal_open = true;
    set_preferred_menu_theme(!st.theme.apps_use_light_theme);

    if let Some(menu) = OwnedMenu::from_raw(unsafe { CreatePopupMenu().unwrap_or_default() }) {
        let items = [
            (IDM_ROW_RENAME, "重命名自定义别名..."),
            (
                IDM_ROW_PIN,
                if is_pinned {
                    "取消固定为主显示设备"
                } else {
                    "固定为主显示设备"
                },
            ),
        ];
        for (id, label) in items {
            let wide = to_wide_null(label);
            unsafe {
                let _ = AppendMenuW(menu.raw(), MF_STRING, id as usize, PCWSTR(wide.as_ptr()));
            }
        }

        // Device Icon Type submenu
        if let Some(cat_menu) =
            OwnedMenu::from_raw(unsafe { CreatePopupMenu().unwrap_or_default() })
        {
            let cats = [
                (IDM_CAT_AUTO, None, "自动识别"),
                (IDM_CAT_MOUSE, Some(DeviceCategory::Mouse), "鼠标"),
                (IDM_CAT_KEYBOARD, Some(DeviceCategory::Keyboard), "键盘"),
                (IDM_CAT_HEADSET, Some(DeviceCategory::Headset), "耳机"),
                (IDM_CAT_GAMEPAD, Some(DeviceCategory::Gamepad), "手柄"),
                (IDM_CAT_GENERIC, Some(DeviceCategory::Generic), "通用电池"),
            ];
            for (cid, val, label) in cats {
                let wide = to_wide_null(label);
                let flags = MF_STRING | if cat_override == val { MF_CHECKED } else { MF_UNCHECKED };
                unsafe {
                    let _ = AppendMenuW(cat_menu.raw(), flags, cid as usize, PCWSTR(wide.as_ptr()));
                }
            }
            let sub_title = to_wide_null("设置设备图标类型");
            unsafe {
                let _ = AppendMenuW(
                    menu.raw(),
                    MF_POPUP,
                    cat_menu.into_raw().0 as usize,
                    PCWSTR(sub_title.as_ptr()),
                );
            }
        }

        let hide_wide = to_wide_null("隐藏此设备");
        unsafe {
            let _ = AppendMenuW(
                menu.raw(),
                MF_STRING,
                IDM_ROW_HIDE as usize,
                PCWSTR(hide_wide.as_ptr()),
            );
        }

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let cmd = unsafe {
            TrackPopupMenuEx(
                menu.raw(),
                (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0,
                pt.x,
                pt.y,
                hwnd,
                None,
            )
        };
        match cmd.0 as u32 {
            IDM_ROW_RENAME => {
                if let Some(new_name) =
                    show_rename_dialog(hwnd, current_name, !st.theme.apps_use_light_theme)
                {
                    let _ = st.ui_cmd_tx.send(UiCommand::RenameDevice {
                        id: dev_id,
                        alias: Some(new_name),
                    });
                }
            }
            IDM_ROW_PIN => {
                let next = if is_pinned { None } else { Some(dev_id) };
                let _ = st.ui_cmd_tx.send(UiCommand::SetPinnedDevice(next));
            }
            IDM_ROW_HIDE => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceHidden {
                    id: dev_id,
                    hidden: true,
                });
            }
            IDM_CAT_AUTO => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceCategory {
                    id: dev_id,
                    category: None,
                });
            }
            IDM_CAT_MOUSE => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceCategory {
                    id: dev_id,
                    category: Some(DeviceCategory::Mouse),
                });
            }
            IDM_CAT_KEYBOARD => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceCategory {
                    id: dev_id,
                    category: Some(DeviceCategory::Keyboard),
                });
            }
            IDM_CAT_HEADSET => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceCategory {
                    id: dev_id,
                    category: Some(DeviceCategory::Headset),
                });
            }
            IDM_CAT_GAMEPAD => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceCategory {
                    id: dev_id,
                    category: Some(DeviceCategory::Gamepad),
                });
            }
            IDM_CAT_GENERIC => {
                let _ = st.ui_cmd_tx.send(UiCommand::SetDeviceCategory {
                    id: dev_id,
                    category: Some(DeviceCategory::Generic),
                });
            }
            _ => {}
        }
    }

    st.modal_open = false;
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

fn ensure_render_target(st: &mut FlyoutState) -> windows::core::Result<()> {
    if st.render_target.is_some() {
        return Ok(());
    }

    // Pure CPU software DC render target: zero D3D11 / DXGI / GPU driver memory overhead!
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: st.dpi as f32,
        dpiY: st.dpi as f32,
        ..Default::default()
    };

    let rt = unsafe { st.d2d_factory.CreateDCRenderTarget(&rt_props)? };
    st.render_target = Some(rt);
    Ok(())
}

fn paint_flyout(hwnd: HWND, paint_dc: HDC, st: &mut FlyoutState) {
    if ensure_render_target(st).is_err() {
        return;
    }
    let Some(ref rt) = st.render_target else {
        return;
    };

    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let width_px = (rc.right - rc.left).max(1);
    let height_px = (rc.bottom - rc.top).max(1);

    let Some(mem_dc) = OwnedDc::from_raw(unsafe { CreateCompatibleDC(paint_dc) }) else {
        return;
    };
    let Some(mem_bmp) =
        OwnedBitmap::from_raw(unsafe { CreateCompatibleBitmap(paint_dc, width_px, height_px) })
    else {
        return;
    };
    let prev_obj = unsafe { SelectObject(mem_dc.raw(), mem_bmp.raw()) };
    if unsafe { rt.BindDC(mem_dc.raw(), &rc) }.is_err() {
        unsafe {
            SelectObject(mem_dc.raw(), prev_obj);
        }
        return;
    }

    let scale = (st.dpi as f32 / 96.0).max(1.0);
    let rt_w_dip = width_px as f32 / scale;
    let rt_h_dip = height_px as f32 / scale;

    let dark = !st.theme.apps_use_light_theme;
    let bg = if dark {
        color_rgb(24, 25, 30, 1.0)
    } else {
        color_rgb(245, 247, 251, 1.0)
    };
    let card_bg = if dark {
        color_rgb(35, 37, 44, 1.0)
    } else {
        color_rgb(255, 255, 255, 1.0)
    };
    let card_hover = if dark {
        color_rgb(45, 48, 57, 1.0)
    } else {
        color_rgb(239, 244, 252, 1.0)
    };
    let card_border = if dark {
        color_rgb(56, 60, 72, 1.0)
    } else {
        color_rgb(224, 229, 238, 1.0)
    };
    let text_primary = if dark {
        color_rgb(246, 247, 250, 1.0)
    } else {
        color_rgb(18, 22, 29, 1.0)
    };
    let text_muted = if dark {
        color_rgb(154, 160, 174, 1.0)
    } else {
        color_rgb(104, 113, 128, 1.0)
    };
    let track_bg = if dark {
        color_rgb(56, 60, 70, 1.0)
    } else {
        color_rgb(226, 231, 240, 1.0)
    };
    let badge_bg = if dark {
        color_rgb(50, 55, 68, 1.0)
    } else {
        color_rgb(232, 238, 248, 1.0)
    };
    let icon_tile_bg = if dark {
        color_rgb(46, 50, 60, 1.0)
    } else {
        color_rgb(240, 244, 250, 1.0)
    };

    let Ok(brush_text) = (unsafe { rt.CreateSolidColorBrush(&text_primary, None) }) else {
        return;
    };
    let Ok(brush_muted) = (unsafe { rt.CreateSolidColorBrush(&text_muted, None) }) else {
        return;
    };
    let Ok(brush_card) = (unsafe { rt.CreateSolidColorBrush(&card_bg, None) }) else {
        return;
    };
    let Ok(brush_hover) = (unsafe { rt.CreateSolidColorBrush(&card_hover, None) }) else {
        return;
    };
    let Ok(brush_card_border) = (unsafe { rt.CreateSolidColorBrush(&card_border, None) }) else {
        return;
    };
    let Ok(brush_track) = (unsafe { rt.CreateSolidColorBrush(&track_bg, None) }) else {
        return;
    };
    let Ok(brush_badge) = (unsafe { rt.CreateSolidColorBrush(&badge_bg, None) }) else {
        return;
    };
    let Ok(brush_tile) = (unsafe { rt.CreateSolidColorBrush(&icon_tile_bg, None) }) else {
        return;
    };

    let Ok(fmt_title) = create_text_format(&st.dwrite_factory, 15.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING) else {
        return;
    };
    let Ok(fmt_name) = create_text_format(&st.dwrite_factory, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING) else {
        return;
    };
    let Ok(fmt_sub) = create_text_format(&st.dwrite_factory, 11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING) else {
        return;
    };
    let Ok(fmt_pct) = create_text_format(&st.dwrite_factory, 15.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING) else {
        return;
    };
    let Ok(fmt_center) = create_text_format(&st.dwrite_factory, 10.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER) else {
        return;
    };

    let Ok(rt_base) = rt.cast::<ID2D1RenderTarget>() else {
        return;
    };

    unsafe {
        rt.BeginDraw();
        rt.Clear(Some(&bg));

        let visible_devices: Vec<&DeviceInfo> = st
            .snapshot
            .as_ref()
            .map(|s| s.visible_devices())
            .unwrap_or_default();

        // Header: PowerDeck title + device count badge + Refresh button
        draw_text(
            rt,
            "PowerDeck",
            &fmt_title,
            D2D_RECT_F {
                left: PADDING_DIP + 2.0,
                top: 11.0,
                right: 120.0,
                bottom: 37.0,
            },
            &brush_text,
        );

        let count_text = format!("{} 台设备", visible_devices.len());
        let count_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 112.0,
                top: 15.0,
                right: 174.0,
                bottom: 33.0,
            },
            radiusX: 9.0,
            radiusY: 9.0,
        };
        rt.FillRoundedRectangle(&count_rr, &brush_badge);
        draw_text(rt, &count_text, &fmt_center, count_rr.rect, &brush_muted);

        let btn_rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: CARD_WIDTH_DIP - 74.0,
                top: 11.0,
                right: CARD_WIDTH_DIP - PADDING_DIP,
                bottom: 36.0,
            },
            radiusX: 7.0,
            radiusY: 7.0,
        };
        rt.FillRoundedRectangle(
            &btn_rect,
            if st.hover_refresh { &brush_hover } else { &brush_card },
        );
        rt.DrawRoundedRectangle(&btn_rect, &brush_card_border, 1.0, None);
        draw_text(rt, "刷新", &fmt_center, btn_rect.rect, &brush_text);

        // Subtle header divider
        rt.DrawLine(
            D2D_POINT_2F { x: PADDING_DIP, y: HEADER_H_DIP - 4.0 },
            D2D_POINT_2F { x: CARD_WIDTH_DIP - PADDING_DIP, y: HEADER_H_DIP - 4.0 },
            &brush_card_border,
            0.8,
            None,
        );

        let now = SystemTime::now();

        if visible_devices.is_empty() {
            let empty_rect = D2D_RECT_F {
                left: PADDING_DIP + 4.0,
                top: HEADER_H_DIP + 14.0,
                right: CARD_WIDTH_DIP - PADDING_DIP - 4.0,
                bottom: HEADER_H_DIP + 64.0,
            };
            draw_text(
                rt,
                "暂未发现无线设备，右键可添加未知 2.4G 设备",
                &fmt_sub,
                empty_rect,
                &brush_muted,
            );
        } else {
            let threshold = st
                .snapshot
                .as_ref()
                .map(|s| s.low_battery_threshold)
                .unwrap_or(20);
            let pinned = st
                .snapshot
                .as_ref()
                .and_then(|s| s.pinned_device_id.as_ref());

            for (idx, dev) in visible_devices.iter().enumerate() {
                let top = HEADER_H_DIP + 4.0 + (idx as f32 * ROW_H_DIP) - st.scroll_offset;
                let bottom = top + ROW_H_DIP - 10.0;
                if bottom < HEADER_H_DIP || top > (rt_h_dip - FOOTER_H_DIP) {
                    continue;
                }

                let row_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: PADDING_DIP,
                        top,
                        right: CARD_WIDTH_DIP - PADDING_DIP,
                        bottom,
                    },
                    radiusX: 11.0,
                    radiusY: 11.0,
                };
                let is_hovered = st.hover_row == Some(idx);
                rt.FillRoundedRectangle(
                    &row_rr,
                    if is_hovered { &brush_hover } else { &brush_card },
                );
                rt.DrawRoundedRectangle(&row_rr, &brush_card_border, 1.0, None);

                let fill_color = battery_accent_color(dev, threshold, 1.0);
                let pct_brush = rt
                    .CreateSolidColorBrush(&fill_color, None)
                    .unwrap_or_else(|_| brush_text.clone());

                // Left squircle device icon tile (38x38 DIP)
                let tile_left = PADDING_DIP + 12.0;
                let tile_top = top + (bottom - top - 38.0) * 0.5;
                let tile_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: tile_left,
                        top: tile_top,
                        right: tile_left + 38.0,
                        bottom: tile_top + 38.0,
                    },
                    radiusX: 10.0,
                    radiusY: 10.0,
                };
                rt.FillRoundedRectangle(&tile_rr, &brush_tile);
                if let Ok(icon_brush) = pct_brush.cast::<ID2D1Brush>() {
                    draw_device_icon(
                        &rt_base,
                        dev.category(),
                        D2D_RECT_F {
                            left: tile_left + 8.0,
                            top: tile_top + 8.0,
                            right: tile_left + 30.0,
                            bottom: tile_top + 30.0,
                        },
                        &icon_brush,
                    );
                }

                let content_left = tile_left + 48.0;
                let content_right = CARD_WIDTH_DIP - PADDING_DIP - 12.0;

                // Device Name + Pin indicator
                let is_pinned = pinned == Some(&dev.id);
                let title = if is_pinned {
                    format!("★ {}", dev.display_name())
                } else {
                    dev.display_name().to_string()
                };
                draw_text(
                    rt,
                    &title,
                    &fmt_name,
                    D2D_RECT_F {
                        left: content_left,
                        top: top + 8.0,
                        right: content_right - 108.0,
                        bottom: top + 30.0,
                    },
                    &brush_text,
                );

                // Protocol Pill Badge
                let badge_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: content_right - 102.0,
                        top: top + 10.0,
                        right: content_right - 56.0,
                        bottom: top + 27.0,
                    },
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                rt.FillRoundedRectangle(&badge_rr, &brush_badge);
                draw_text(
                    rt,
                    dev.protocol.badge_text(),
                    &fmt_center,
                    badge_rr.rect,
                    &brush_muted,
                );

                // Percentage text + optional charging bolt
                let pct_str = dev
                    .level
                    .map(|l| format!("{l}%"))
                    .unwrap_or_else(|| "--".into());
                let pct_right = if dev.charging.is_charging() {
                    content_right - 14.0
                } else {
                    content_right
                };
                draw_text(
                    rt,
                    &pct_str,
                    &fmt_pct,
                    D2D_RECT_F {
                        left: content_right - 58.0,
                        top: top + 7.0,
                        right: pct_right,
                        bottom: top + 30.0,
                    },
                    &pct_brush,
                );
                if dev.charging.is_charging() {
                    if let Ok(bolt_brush) = pct_brush.cast::<ID2D1Brush>() {
                        draw_lightning_bolt(
                            &rt_base,
                            D2D_RECT_F {
                                left: content_right - 12.0,
                                top: top + 12.0,
                                right: content_right,
                                bottom: top + 26.0,
                            },
                            &bolt_brush,
                        );
                    }
                }

                // Sleek rounded progress bar (5.5 DIP tall)
                let bar_top = top + 35.0;
                let bar_bottom = top + 40.5;
                let track_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: content_left,
                        top: bar_top,
                        right: content_right,
                        bottom: bar_bottom,
                    },
                    radiusX: 2.75,
                    radiusY: 2.75,
                };
                rt.FillRoundedRectangle(&track_rr, &brush_track);

                if let Some(lvl) = dev.level {
                    let frac = (lvl.min(100) as f32) / 100.0;
                    let fill_w = ((content_right - content_left) * frac).max(5.5);
                    let fill_rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: content_left,
                            top: bar_top,
                            right: (content_left + fill_w).min(content_right),
                            bottom: bar_bottom,
                        },
                        radiusX: 2.75,
                        radiusY: 2.75,
                    };
                    rt.FillRoundedRectangle(&fill_rr, &pct_brush);
                }

                // Subtext: charging status + relative timestamp
                let rel = dev.format_relative_time(now);
                let chg_txt = dev.charging.status_text();
                let sub = if !chg_txt.is_empty() && !dev.is_sleeping && dev.is_connected {
                    format!("{chg_txt} · {rel}")
                } else {
                    rel
                };
                draw_text(
                    rt,
                    &sub,
                    &fmt_sub,
                    D2D_RECT_F {
                        left: content_left,
                        top: top + 46.0,
                        right: content_right,
                        bottom: bottom - 4.0,
                    },
                    &brush_muted,
                );
            }
        }

        // Subtle footer hint
        draw_text(
            rt,
            "拖动任务栏电量条可微调位置 · 右键卡片可重命名或固定",
            &fmt_sub,
            D2D_RECT_F {
                left: PADDING_DIP + 2.0,
                top: rt_h_dip - FOOTER_H_DIP,
                right: CARD_WIDTH_DIP - PADDING_DIP,
                bottom: rt_h_dip - 4.0,
            },
            &brush_muted,
        );

        // Subtle 1px outer card border
        let border_color = if dark {
            color_rgb(66, 70, 82, 1.0)
        } else {
            color_rgb(206, 212, 222, 1.0)
        };
        if let Ok(border_brush) = rt.CreateSolidColorBrush(&border_color, None) {
            let frame = D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: (rt_w_dip - 0.5).max(1.0),
                bottom: (rt_h_dip - 0.5).max(1.0),
            };
            rt.DrawRectangle(&frame, &border_brush, 1.0, None);
        }

        if rt.EndDraw(None, None).is_err() {
            st.render_target = None;
        } else {
            let _ = BitBlt(paint_dc, 0, 0, width_px, height_px, mem_dc.raw(), 0, 0, SRCCOPY);
        }
        SelectObject(mem_dc.raw(), prev_obj);
    }
}

fn color_rgb(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn create_text_format(
    factory: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
) -> windows::core::Result<windows::Win32::Graphics::DirectWrite::IDWriteTextFormat> {
    let fmt = unsafe {
        factory.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-CN"),
        )?
    };
    unsafe {
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    }
    Ok(fmt)
}

unsafe fn draw_text(
    rt: &ID2D1DCRenderTarget,
    text: &str,
    fmt: &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let wide = to_wide_null(text);
    let slice = &wide[..wide.len().saturating_sub(1)];
    rt.DrawText(
        slice,
        fmt,
        &rect,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

// --- Lightweight native Win32 Rename Dialog ---

struct RenameDialogState {
    edit_hwnd: HWND,
    result: Option<String>,
    done: bool,
    _font: Option<OwnedFont>,
}

const ID_RENAME_EDIT: usize = 5001;
const ID_RENAME_OK: usize = 5002;
const ID_RENAME_CANCEL: usize = 5003;

fn show_rename_dialog(owner: HWND, current_name: &str, dark_mode: bool) -> Option<String> {
    let hinstance = unsafe { GetModuleHandleW(None).ok()? };
    let class_name = to_wide_null(RENAME_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(rename_dlg_proc),
        hInstance: hinstance.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
            (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut _,
        ),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_TOPMOST,
            PCWSTR(class_name.as_ptr()),
            w!("重命名设备"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            (pt.x - 160).max(40),
            (pt.y - 60).max(40),
            330,
            140,
            owner,
            None,
            hinstance,
            None,
        )
        .ok()?
    };
    apply_window_dark_mode(hwnd, dark_mode);

    let font = OwnedFont::from_raw(unsafe {
        CreateFontW(
            -14,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            DEFAULT_QUALITY.0 as u32,
            FF_SWISS.0 as u32,
            w!("Segoe UI"),
        )
    });

    let init_wide = to_wide_null(current_name);
    let edit = unsafe {
        CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR(init_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            16,
            18,
            282,
            26,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_RENAME_EDIT as *mut _),
            hinstance,
            None,
        )
        .ok()?
    };

    let ok_btn = unsafe {
        CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("确定"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            134,
            58,
            78,
            28,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_RENAME_OK as *mut _),
            hinstance,
            None,
        )
        .ok()?
    };

    let cancel_btn = unsafe {
        CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("取消"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            220,
            58,
            78,
            28,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_RENAME_CANCEL as *mut _),
            hinstance,
            None,
        )
        .ok()?
    };

    if let Some(ref f) = font {
        for ctrl in [edit, ok_btn, cancel_btn] {
            unsafe {
                let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(f.raw().0 as usize), LPARAM(1));
            }
        }
    }

    let mut dlg_state = RenameDialogState {
        edit_hwnd: edit,
        result: None,
        done: false,
        _font: font,
    };

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut dlg_state as *mut RenameDialogState) as isize);
        let _ = SetFocus(edit);
    }

    let mut msg = MSG::default();
    while !dlg_state.done {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.message == WM_KEYDOWN {
            if msg.wParam.0 == VK_RETURN.0 as usize {
                unsafe {
                    let _ = SendMessageW(hwnd, WM_COMMAND, WPARAM(ID_RENAME_OK), LPARAM(0));
                }
                continue;
            } else if msg.wParam.0 == VK_ESCAPE.0 as usize {
                dlg_state.done = true;
                break;
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
    dlg_state.result
}

unsafe extern "system" fn rename_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RenameDialogState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                if id == ID_RENAME_OK {
                    let mut buf = [0u16; 128];
                    let len = GetWindowTextW(st.edit_hwnd, &mut buf) as usize;
                    st.result = Some(from_wide_slice(&buf[..len]));
                    st.done = true;
                    return LRESULT(0);
                } else if id == ID_RENAME_CANCEL {
                    st.done = true;
                    return LRESULT(0);
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE => {
                st.done = true;
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::icon_renderer::IconRenderer;
    use crate::win32::raii::ComGuard;

    #[test]
    fn flyout_creates_hwnd_render_target_without_pixel_format_error() {
        let _com = ComGuard::init_sta();
        let renderer = IconRenderer::new().expect("IconRenderer::new should succeed");
        let (tx, _rx) = crossbeam_channel::unbounded();
        let flyout = FlyoutWindow::create(
            renderer.d2d_factory().clone(),
            renderer.dwrite_factory().clone(),
            tx,
        )
        .expect("FlyoutWindow::create should succeed");

        let st = get_state_mut(flyout.hwnd).expect("FlyoutState should exist");
        ensure_render_target(st)
            .expect("CreateDCRenderTarget with SOFTWARE mode should succeed");
        assert!(st.render_target.is_some());

        flyout.destroy();
    }
}
