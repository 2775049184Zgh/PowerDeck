use std::ffi::c_void;
use std::mem::size_of;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON;

use super::raii::{to_wide_null, OwnedLibrary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeInfo {
    /// True if the Windows taskbar/shell uses Light Theme.
    pub system_uses_light_theme: bool,
    /// True if Windows apps use Light Theme.
    pub apps_use_light_theme: bool,
}

impl Default for ThemeInfo {
    fn default() -> Self {
        Self {
            system_uses_light_theme: false,
            apps_use_light_theme: false,
        }
    }
}

pub fn query_theme_info() -> ThemeInfo {
    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    }
    .is_err()
    {
        return ThemeInfo::default();
    }

    let system_light = query_reg_dword(hkey, "SystemUsesLightTheme").unwrap_or(0) != 0;
    let apps_light = query_reg_dword(hkey, "AppsUseLightTheme").unwrap_or(0) != 0;
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    ThemeInfo {
        system_uses_light_theme: system_light,
        apps_use_light_theme: apps_light,
    }
}

fn query_reg_dword(hkey: HKEY, value_name: &str) -> Option<u32> {
    let name = to_wide_null(value_name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    if ok.is_ok() && value_type == REG_DWORD {
        Some(data)
    } else {
        None
    }
}

pub fn get_window_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

pub fn get_monitor_dpi_at_point(pt: POINT) -> u32 {
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY) };
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x >= 96
    {
        dpi_x
    } else {
        96
    }
}

/// Returns the ideal square tray icon pixel size (16..=32+) for the given DPI.
pub fn get_small_icon_size(dpi: u32) -> u32 {
    let metric = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
    if metric >= 16 {
        (metric as u32).clamp(16, 48)
    } else {
        ((16 * dpi + 48) / 96).clamp(16, 48)
    }
}

/// Applies Win11 rounded corners and dark/light immersive mode.
/// Gracefully degrades on Windows 10 where newer DWM attributes are unsupported.
pub fn apply_flyout_dwm_style(hwnd: HWND, dark_mode: bool) {
    apply_window_dark_mode(hwnd, dark_mode);

    let corner = DWMWCP_ROUND;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<u32>() as u32,
        )
    };
}

pub fn apply_window_dark_mode(hwnd: HWND, dark_mode: bool) {
    let dark = BOOL::from(dark_mode);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const c_void,
            size_of::<BOOL>() as u32,
        )
    };
}

/// Enables Win10/11 immersive dark/light native popup menus via uxtheme.dll ordinals 135 & 136.
pub fn set_preferred_menu_theme(dark_mode: bool) {
    let dll = to_wide_null("uxtheme.dll");
    let Ok(raw) = (unsafe { LoadLibraryW(PCWSTR(dll.as_ptr())) }) else {
        return;
    };
    let Some(lib) = OwnedLibrary::from_raw(raw) else {
        return;
    };

    unsafe {
        // Ordinal 135: SetPreferredAppMode(AllowDark=1, ForceDark=2, ForceLight=3)
        if let Some(proc) = GetProcAddress(lib.raw(), PCSTR(135usize as *const u8)) {
            let func: extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
            func(if dark_mode { 2 } else { 3 });
        }
        // Ordinal 136: FlushMenuThemes()
        if let Some(proc) = GetProcAddress(lib.raw(), PCSTR(136usize as *const u8)) {
            let func: extern "system" fn() = std::mem::transmute(proc);
            func();
        }
    }
}
