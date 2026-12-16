use std::ffi::c_void;
use std::mem::size_of;
use windows::core::GUID;
use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    RegisterDeviceNotificationW, DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W,
    DEVICE_NOTIFY_WINDOW_HANDLE,
};

use super::raii::OwnedDeviceNotify;

/// GUID_BTHPORT_DEVICE_INTERFACE {0850302A-B344-4fda-9BE9-90576B8D46F0}
const GUID_BTHPORT_DEVICE_INTERFACE: GUID =
    GUID::from_u128(0x0850302A_B344_4FDA_9BE9_90576B8D46F0);

/// GUID_BLUETOOTHLE_DEVICE_INTERFACE {781aee18-7733-4ce4-add0-91f41c67b592}
const GUID_BLUETOOTHLE_DEVICE_INTERFACE: GUID =
    GUID::from_u128(0x781AEE18_7733_4CE4_ADD0_91F41C67B592);

/// Returns how many seconds have elapsed since the last keyboard or mouse input.
pub fn idle_duration_secs() -> u64 {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        let now = unsafe { GetTickCount() };
        let elapsed_ms = now.wrapping_sub(info.dwTime);
        (elapsed_ms / 1000) as u64
    } else {
        0
    }
}

pub fn register_session_notification(hwnd: HWND) -> bool {
    unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok() }
}

pub fn unregister_session_notification(hwnd: HWND) {
    unsafe {
        let _ = WTSUnRegisterSessionNotification(hwnd);
    }
}

/// Registers WM_DEVICECHANGE notifications for HID and Bluetooth interfaces.
pub fn register_device_notifications(hwnd: HWND) -> Vec<OwnedDeviceNotify> {
    let hid_guid = unsafe { HidD_GetHidGuid() };
    let guids = [
        hid_guid,
        GUID_BTHPORT_DEVICE_INTERFACE,
        GUID_BLUETOOTHLE_DEVICE_INTERFACE,
    ];
    let mut handles = Vec::new();
    for guid in guids {
        let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_reserved: 0,
            dbcc_classguid: guid,
            dbcc_name: [0],
        };
        if let Ok(raw) = unsafe {
            RegisterDeviceNotificationW(
                windows::Win32::Foundation::HANDLE(hwnd.0),
                &filter as *const _ as *const c_void,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        } {
            if let Some(owned) = OwnedDeviceNotify::from_raw(raw) {
                handles.push(owned);
            }
        }
    }
    handles
}

/// Hints Windows to trim unused one-time initialization pages from the working set.
pub fn trim_process_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}
