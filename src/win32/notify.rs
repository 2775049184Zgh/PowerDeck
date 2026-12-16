use std::fs::{self, File};
use std::io::Write;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, MAX_PATH, RECT};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SZ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_RoamingAppData, SHGetKnownFolderPath, Shell_NotifyIconGetRect, Shell_NotifyIconW,
    KF_FLAG_DEFAULT, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_USER, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICONDATAW_0, NOTIFYICONIDENTIFIER,
    NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;

use super::raii::{copy_wide_fixed, from_wide_slice, to_wide_null, OwnedIcon};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "PowerDeck";

/// Registers the broadcast message sent by explorer.exe whenever the taskbar is recreated.
pub fn register_taskbar_created_message() -> u32 {
    let msg = to_wide_null("TaskbarCreated");
    unsafe { RegisterWindowMessageW(PCWSTR(msg.as_ptr())) }
}

/// Manages a single Shell_NotifyIconW instance and owns its active HICON via RAII.
pub struct TrayIconSlot {
    hwnd: HWND,
    id: u32,
    callback_msg: u32,
    icon: Option<OwnedIcon>,
    tooltip: String,
    added: bool,
}

impl TrayIconSlot {
    pub fn new(hwnd: HWND, id: u32, callback_msg: u32) -> Self {
        Self {
            hwnd,
            id,
            callback_msg,
            icon: None,
            tooltip: String::new(),
            added: false,
        }
    }

    #[allow(dead_code)]
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn update(&mut self, new_icon: OwnedIcon, tooltip: &str) -> bool {
        let mut nid = self.base_nid();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = self.callback_msg;
        nid.hIcon = new_icon.raw();
        copy_wide_fixed(tooltip, &mut nid.szTip);

        let ok = if !self.added {
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
            if added {
                let mut ver = self.base_nid();
                ver.Anonymous = NOTIFYICONDATAW_0 {
                    uVersion: NOTIFYICON_VERSION_4,
                };
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_SETVERSION, &ver);
                }
                self.added = true;
            }
            added
        } else {
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool()
        };

        if ok {
            // Replace icon; the previous OwnedIcon drops here and calls DestroyIcon automatically.
            self.icon = Some(new_icon);
            self.tooltip = tooltip.to_string();
        }
        ok
    }

    /// Re-registers the icon after explorer.exe restarts (`TaskbarCreated`).
    pub fn recreate(&mut self) {
        self.added = false;
        if let Some(icon) = self.icon.take() {
            let tip = self.tooltip.clone();
            let _ = self.update(icon, &tip);
        }
    }

    /// Sends a Windows 10/11 modern Toast-styled balloon notification via Shell_NotifyIconW.
    pub fn show_notification(&self, title: &str, body: &str) -> bool {
        if !self.added {
            return false;
        }
        let mut nid = self.base_nid();
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_USER;
        if let Some(ref icon) = self.icon {
            nid.hBalloonIcon = icon.raw();
        }
        copy_wide_fixed(title, &mut nid.szInfoTitle);
        copy_wide_fixed(body, &mut nid.szInfo);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool()
    }

    /// Returns the screen bounding rectangle of this tray icon, if available.
    pub fn get_rect(&self) -> Option<RECT> {
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: self.id,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconGetRect(&ident).ok() }
    }

    pub fn remove(&mut self) {
        if self.added {
            let nid = self.base_nid();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        self.icon = None;
    }

    fn base_nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.id,
            ..Default::default()
        }
    }
}

impl Drop for TrayIconSlot {
    fn drop(&mut self) {
        self.remove();
    }
}

pub fn get_roaming_appdata_dir() -> Option<PathBuf> {
    let pwstr =
        unsafe { SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None).ok()? };
    let path_str = unsafe { pwstr.to_string().ok() };
    unsafe {
        CoTaskMemFree(Some(pwstr.0 as *const _));
    }
    path_str.map(PathBuf::from)
}

pub fn current_exe_path() -> Option<PathBuf> {
    let mut buf = vec![0u16; MAX_PATH as usize * 4];
    let len = unsafe { GetModuleFileNameW(None, &mut buf) };
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(from_wide_slice(&buf[..len as usize])))
}

/// Writes `content` to a `.tmp` sibling file, flushes to disk, and atomically replaces `path`.
pub fn atomic_write_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("json.tmp");
    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(content)?;
        f.sync_all()?;
    }

    let tmp_wide = to_wide_null(&tmp_path.to_string_lossy());
    let dst_wide = to_wide_null(&path.to_string_lossy());
    unsafe {
        MoveFileExW(
            PCWSTR(tmp_wide.as_ptr()),
            PCWSTR(dst_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    }
    Ok(())
}

pub fn is_autostart_enabled() -> bool {
    let subkey = to_wide_null(RUN_SUBKEY);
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
        return false;
    }
    let val_name = to_wide_null(RUN_VALUE_NAME);
    let exists = unsafe {
        RegQueryValueExW(hkey, PCWSTR(val_name.as_ptr()), None, None, None, None).is_ok()
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    exists
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let subkey = to_wide_null(RUN_SUBKEY);
    let mut hkey = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| e.to_string())?;
    }

    let val_name = to_wide_null(RUN_VALUE_NAME);
    let result = if enabled {
        let exe = current_exe_path().ok_or_else(|| "cannot resolve executable path".to_string())?;
        let quoted = format!("\"{}\"", exe.to_string_lossy());
        let data = to_wide_null(&quoted);
        let bytes = unsafe {
            std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * size_of::<u16>())
        };
        unsafe {
            RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), 0, REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| e.to_string())
        }
    } else {
        unsafe {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
        }
        Ok(())
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result
}
