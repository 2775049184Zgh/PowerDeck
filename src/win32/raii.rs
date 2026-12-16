use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, HDEVINFO,
};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HMODULE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Graphics::Gdi::{DeleteDC, DeleteObject, HBITMAP, HBRUSH, HDC, HFONT};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, ReleaseMutex, ResetEvent, SetEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DestroyMenu, UnregisterDeviceNotification, HDEVNOTIFY, HICON, HMENU,
};

pub fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn from_wide_slice(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn copy_wide_fixed(src: &str, dst: &mut [u16]) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let max_chars = dst.len() - 1;
    for (slot, ch) in dst[..max_chars].iter_mut().zip(src.encode_utf16()) {
        *slot = ch;
    }
}

/// RAII wrapper for Win32 HICON (calls DestroyIcon on Drop).
#[derive(Debug)]
pub struct OwnedIcon(HICON);

unsafe impl Send for OwnedIcon {}

impl OwnedIcon {
    pub fn from_raw(icon: HICON) -> Option<Self> {
        if icon.is_invalid() {
            None
        } else {
            Some(Self(icon))
        }
    }

    pub fn raw(&self) -> HICON {
        self.0
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
            self.0 = HICON::default();
        }
    }
}

/// RAII wrapper for Win32 HANDLE (calls CloseHandle on Drop).
#[derive(Debug)]
pub struct OwnedHandle(HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub fn from_raw(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() || handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub fn create_manual_event(initial_state: bool) -> windows::core::Result<Self> {
        let handle = unsafe { CreateEventW(None, true, initial_state, PCWSTR::null())? };
        Ok(Self(handle))
    }

    pub fn set_event(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }

    #[allow(dead_code)]
    pub fn reset_event(&self) {
        unsafe {
            let _ = ResetEvent(self.0);
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

/// RAII wrapper for SetupAPI HDEVINFO.
#[derive(Debug)]
pub struct OwnedDevInfo(HDEVINFO);

impl OwnedDevInfo {
    pub fn from_raw(info: HDEVINFO) -> Option<Self> {
        if info.is_invalid() {
            None
        } else {
            Some(Self(info))
        }
    }

    pub fn raw(&self) -> HDEVINFO {
        self.0
    }
}

impl Drop for OwnedDevInfo {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
            self.0 = HDEVINFO::default();
        }
    }
}

/// RAII wrapper for Win32 HMENU.
#[derive(Debug)]
pub struct OwnedMenu(HMENU);

impl OwnedMenu {
    pub fn from_raw(menu: HMENU) -> Option<Self> {
        if menu.is_invalid() {
            None
        } else {
            Some(Self(menu))
        }
    }

    pub fn raw(&self) -> HMENU {
        self.0
    }

    /// Transfers ownership to a parent menu (which will destroy it automatically).
    pub fn into_raw(mut self) -> HMENU {
        let h = self.0;
        self.0 = HMENU::default();
        h
    }
}

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
            self.0 = HMENU::default();
        }
    }
}

/// RAII wrapper for global named single-instance Mutex.
#[derive(Debug)]
pub struct OwnedMutex {
    handle: HANDLE,
    owned: bool,
}

impl OwnedMutex {
    pub fn try_acquire_single_instance(name: &str) -> windows::core::Result<Option<Self>> {
        let wide = to_wide_null(name);
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr()))? };
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(Self {
            handle,
            owned: true,
        }))
    }
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        if !self.handle.is_invalid() && !self.handle.0.is_null() {
            unsafe {
                if self.owned {
                    let _ = ReleaseMutex(self.handle);
                }
                let _ = CloseHandle(self.handle);
            }
            self.handle = HANDLE::default();
        }
    }
}

/// RAII wrapper for RegisterDeviceNotificationW handle.
#[derive(Debug)]
pub struct OwnedDeviceNotify(HDEVNOTIFY);

impl OwnedDeviceNotify {
    pub fn from_raw(notify: HDEVNOTIFY) -> Option<Self> {
        if notify.is_invalid() {
            None
        } else {
            Some(Self(notify))
        }
    }
}

impl Drop for OwnedDeviceNotify {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = UnregisterDeviceNotification(self.0);
            }
            self.0 = HDEVNOTIFY::default();
        }
    }
}

/// RAII wrapper for GDI HBITMAP.
#[derive(Debug)]
pub struct OwnedBitmap(HBITMAP);

impl OwnedBitmap {
    pub fn from_raw(bmp: HBITMAP) -> Option<Self> {
        if bmp.is_invalid() {
            None
        } else {
            Some(Self(bmp))
        }
    }

    pub fn raw(&self) -> HBITMAP {
        self.0
    }
}

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
            self.0 = HBITMAP::default();
        }
    }
}

/// RAII wrapper for GDI HBRUSH.
#[derive(Debug)]
#[allow(dead_code)]
pub struct OwnedBrush(HBRUSH);

#[allow(dead_code)]
impl OwnedBrush {
    pub fn from_raw(brush: HBRUSH) -> Option<Self> {
        if brush.is_invalid() {
            None
        } else {
            Some(Self(brush))
        }
    }

    pub fn raw(&self) -> HBRUSH {
        self.0
    }
}

impl Drop for OwnedBrush {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
            self.0 = HBRUSH::default();
        }
    }
}

/// RAII wrapper for GDI HFONT.
#[derive(Debug)]
pub struct OwnedFont(HFONT);

impl OwnedFont {
    pub fn from_raw(font: HFONT) -> Option<Self> {
        if font.is_invalid() {
            None
        } else {
            Some(Self(font))
        }
    }

    pub fn raw(&self) -> HFONT {
        self.0
    }
}

impl Drop for OwnedFont {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
            self.0 = HFONT::default();
        }
    }
}

/// RAII wrapper for GDI memory HDC.
#[derive(Debug)]
#[allow(dead_code)]
pub struct OwnedDc(HDC);

#[allow(dead_code)]
impl OwnedDc {
    pub fn from_raw(dc: HDC) -> Option<Self> {
        if dc.is_invalid() {
            None
        } else {
            Some(Self(dc))
        }
    }

    pub fn raw(&self) -> HDC {
        self.0
    }
}

impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
            self.0 = HDC::default();
        }
    }
}

/// RAII wrapper for dynamically loaded DLLs.
#[derive(Debug)]
pub struct OwnedLibrary(HMODULE);

unsafe impl Send for OwnedLibrary {}
unsafe impl Sync for OwnedLibrary {}

impl OwnedLibrary {
    pub fn from_raw(module: HMODULE) -> Option<Self> {
        if module.is_invalid() {
            None
        } else {
            Some(Self(module))
        }
    }

    pub fn raw(&self) -> HMODULE {
        self.0
    }
}

impl Drop for OwnedLibrary {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
            self.0 = HMODULE::default();
        }
    }
}

/// RAII guard for COM initialization per thread.
pub struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub fn init_sta() -> Self {
        Self::init(COINIT_APARTMENTTHREADED)
    }

    pub fn init_mta() -> Self {
        Self::init(COINIT_MULTITHREADED)
    }

    fn init(coinit: COINIT) -> Self {
        let hr = unsafe { CoInitializeEx(None, coinit) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}
