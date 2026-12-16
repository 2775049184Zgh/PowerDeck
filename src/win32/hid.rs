use std::ffi::c_void;
use std::mem::size_of;
use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid,
    HidD_GetManufacturerString, HidD_GetPreparsedData, HidD_GetProductString, HidD_SetFeature,
    HidP_Feature, HidP_GetCaps, HidP_GetUsageValue, HidP_GetValueCaps, HidP_Input,
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_REPORT_TYPE, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    GetLastError, ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{WaitForMultipleObjects, WaitForSingleObject};

use super::raii::{from_wide_slice, to_wide_null, OwnedDevInfo, OwnedHandle};

#[derive(Debug, Error)]
pub enum HidError {
    #[error("failed to open HID device: {0}")]
    OpenFailed(String),
    #[error("HID I/O timed out")]
    Timeout,
    #[error("HID I/O cancelled")]
    Cancelled,
    #[error("HID I/O error: {0}")]
    Io(String),
}

#[derive(Debug, Clone)]
pub struct HidDeviceInfo {
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub input_report_len: usize,
    pub output_report_len: usize,
    pub feature_report_len: usize,
    pub product_name: Option<String>,
    pub manufacturer: Option<String>,
}

impl HidDeviceInfo {
    pub fn display_name(&self) -> String {
        match (&self.manufacturer, &self.product_name) {
            (Some(m), Some(p)) if !p.is_empty() => {
                if p.to_lowercase().contains(&m.to_lowercase()) || m.is_empty() {
                    p.clone()
                } else {
                    format!("{m} {p}")
                }
            }
            (_, Some(p)) if !p.is_empty() => p.clone(),
            _ => format!("HID {:04X}:{:04X}", self.vid, self.pid),
        }
    }
}

/// Enumerates all present HID devices in the system without requesting exclusive access.
pub fn enumerate_hid_devices() -> Vec<HidDeviceInfo> {
    let mut results = Vec::new();
    let hid_guid = unsafe { HidD_GetHidGuid() };
    let dev_info_raw = match unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    } {
        Ok(h) => h,
        Err(_) => return results,
    };
    let Some(dev_info) = OwnedDevInfo::from_raw(dev_info_raw) else {
        return results;
    };

    let mut index = 0u32;
    loop {
        let mut iface_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let ok = unsafe {
            SetupDiEnumDeviceInterfaces(dev_info.raw(), None, &hid_guid, index, &mut iface_data)
        };
        if ok.is_err() {
            break;
        }
        index += 1;

        let mut required_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info.raw(),
                &iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            )
        };
        if required_size == 0 || required_size > 16 * 1024 {
            continue;
        }

        let mut detail_buf = vec![0u8; required_size as usize];
        let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info.raw(),
                &iface_data,
                Some(detail_ptr),
                required_size,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }

        let path = unsafe {
            let str_ptr = std::ptr::addr_of!((*detail_ptr).DevicePath) as *const u16;
            let byte_offset = (str_ptr as usize) - (detail_buf.as_ptr() as usize);
            let max_u16 = (detail_buf.len().saturating_sub(byte_offset)) / 2;
            let slice = std::slice::from_raw_parts(str_ptr, max_u16);
            from_wide_slice(slice)
        };

        if let Some(info) = query_hid_metadata(&path) {
            results.push(info);
        }
    }

    results
}

fn query_hid_metadata(path: &str) -> Option<HidDeviceInfo> {
    let wide = to_wide_null(path);
    // Open with access = 0 so metadata can be queried even on exclusive keyboards/mice.
    let raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?
    };
    let handle = OwnedHandle::from_raw(raw)?;

    let mut attrs = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    if !unsafe { HidD_GetAttributes(handle.raw(), &mut attrs) }.as_bool() {
        return None;
    }

    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(handle.raw(), &mut preparsed) }.as_bool() {
        return None;
    }
    let mut caps = HIDP_CAPS::default();
    let caps_ok = unsafe { HidP_GetCaps(preparsed, &mut caps) } == HIDP_STATUS_SUCCESS;
    unsafe {
        let _ = HidD_FreePreparsedData(preparsed);
    }
    if !caps_ok {
        return None;
    }

    let product_name = query_hid_string(handle.raw(), true);
    let manufacturer = query_hid_string(handle.raw(), false);

    Some(HidDeviceInfo {
        path: path.to_string(),
        vid: attrs.VendorID,
        pid: attrs.ProductID,
        usage_page: caps.UsagePage,
        usage: caps.Usage,
        input_report_len: caps.InputReportByteLength as usize,
        output_report_len: caps.OutputReportByteLength as usize,
        feature_report_len: caps.FeatureReportByteLength as usize,
        product_name,
        manufacturer,
    })
}

fn query_hid_string(handle: HANDLE, product: bool) -> Option<String> {
    let mut buf = [0u16; 128];
    let ok = unsafe {
        if product {
            HidD_GetProductString(handle, buf.as_mut_ptr() as *mut c_void, (buf.len() * 2) as u32)
        } else {
            HidD_GetManufacturerString(
                handle,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * 2) as u32,
            )
        }
    };
    if ok.as_bool() {
        let s = from_wide_slice(&buf).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

/// Safe Overlapped HID handle opened in shared mode (FILE_SHARE_READ | FILE_SHARE_WRITE).
pub struct HidHandle {
    handle: OwnedHandle,
    writable: bool,
}

impl HidHandle {
    pub fn open_read_write(path: &str) -> Result<Self, HidError> {
        let wide = to_wide_null(path);
        let raw = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map_err(|e| HidError::OpenFailed(e.to_string()))?;
        let handle = OwnedHandle::from_raw(raw)
            .ok_or_else(|| HidError::OpenFailed("invalid handle".into()))?;
        Ok(Self {
            handle,
            writable: true,
        })
    }

    pub fn open_read_only(path: &str) -> Result<Self, HidError> {
        let wide = to_wide_null(path);
        let raw = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map_err(|e| HidError::OpenFailed(e.to_string()))?;
        let handle = OwnedHandle::from_raw(raw)
            .ok_or_else(|| HidError::OpenFailed("invalid handle".into()))?;
        Ok(Self {
            handle,
            writable: false,
        })
    }

    #[allow(dead_code)]
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    #[allow(dead_code)]
    pub fn raw(&self) -> HANDLE {
        self.handle.raw()
    }

    pub fn write_report(&self, data: &[u8], timeout_ms: u32) -> Result<usize, HidError> {
        if !self.writable {
            return Err(HidError::Io("handle opened read-only".into()));
        }
        let event = OwnedHandle::create_manual_event(false)
            .map_err(|e| HidError::Io(e.to_string()))?;
        let mut overlapped = OVERLAPPED {
            hEvent: event.raw(),
            ..Default::default()
        };
        let mut written = 0u32;
        let res = unsafe {
            WriteFile(
                self.handle.raw(),
                Some(data),
                Some(&mut written),
                Some(&mut overlapped),
            )
        };
        if let Err(err) = res {
            if unsafe { GetLastError() } != ERROR_IO_PENDING {
                return Err(HidError::Io(err.to_string()));
            }
            let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                unsafe {
                    GetOverlappedResult(self.handle.raw(), &overlapped, &mut written, false)
                        .map_err(|e| HidError::Io(e.to_string()))?;
                }
            } else {
                unsafe {
                    let _ = CancelIoEx(self.handle.raw(), Some(&overlapped));
                    let _ = GetOverlappedResult(self.handle.raw(), &overlapped, &mut written, true);
                }
                return Err(HidError::Timeout);
            }
        }
        Ok(written as usize)
    }

    pub fn read_report(
        &self,
        buf: &mut [u8],
        timeout_ms: u32,
        stop_event: Option<HANDLE>,
    ) -> Result<usize, HidError> {
        let io_event = OwnedHandle::create_manual_event(false)
            .map_err(|e| HidError::Io(e.to_string()))?;
        let mut overlapped = OVERLAPPED {
            hEvent: io_event.raw(),
            ..Default::default()
        };
        let mut read_bytes = 0u32;
        let res = unsafe {
            ReadFile(
                self.handle.raw(),
                Some(buf),
                Some(&mut read_bytes),
                Some(&mut overlapped),
            )
        };

        if let Err(err) = res {
            if unsafe { GetLastError() } != ERROR_IO_PENDING {
                return Err(HidError::Io(err.to_string()));
            }

            let wait = if let Some(stop) = stop_event {
                let handles = [io_event.raw(), stop];
                unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) }
            } else {
                unsafe { WaitForSingleObject(io_event.raw(), timeout_ms) }
            };

            if wait == WAIT_OBJECT_0 {
                unsafe {
                    GetOverlappedResult(self.handle.raw(), &overlapped, &mut read_bytes, false)
                        .map_err(|e| HidError::Io(e.to_string()))?;
                }
            } else {
                unsafe {
                    let _ = CancelIoEx(self.handle.raw(), Some(&overlapped));
                    let _ =
                        GetOverlappedResult(self.handle.raw(), &overlapped, &mut read_bytes, true);
                }
                if wait == WAIT_TIMEOUT {
                    return Err(HidError::Timeout);
                }
                return Err(HidError::Cancelled);
            }
        }
        Ok(read_bytes as usize)
    }

    pub fn get_feature(&self, buf: &mut [u8]) -> Result<(), HidError> {
        let ok = unsafe {
            HidD_GetFeature(
                self.handle.raw(),
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
            )
        };
        if ok.as_bool() {
            Ok(())
        } else {
            Err(HidError::Io("HidD_GetFeature failed".into()))
        }
    }

    pub fn set_feature(&self, buf: &[u8]) -> Result<(), HidError> {
        let ok = unsafe {
            HidD_SetFeature(
                self.handle.raw(),
                buf.as_ptr() as *const c_void,
                buf.len() as u32,
            )
        };
        if ok.as_bool() {
            Ok(())
        } else {
            Err(HidError::Io("HidD_SetFeature failed".into()))
        }
    }

    #[allow(dead_code)]
    pub fn cancel_all(&self) {
        unsafe {
            let _ = CancelIoEx(self.handle.raw(), None);
        }
    }
}

/// Metadata describing a standard HID Battery Strength / Remaining Capacity value capability.
#[derive(Debug, Clone, Copy)]
pub struct HidBatteryValueCap {
    pub is_feature: bool,
    pub report_id: u8,
    pub usage_page: u16,
    pub usage: u16,
    pub logical_min: i32,
    pub logical_max: i32,
}

/// Inspects a HID device's preparsed descriptor for standard USB HID Battery value usages:
/// - UsagePage 0x0006 (Generic Device Controls), Usage 0x0020 (Battery Strength)
/// - UsagePage 0x0085 (Battery System), Usage 0x0066 (RemainingCapacity / RelativeStateOfCharge)
pub fn find_standard_battery_cap(path: &str) -> Option<HidBatteryValueCap> {
    let wide = to_wide_null(path);
    let raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?
    };
    let handle = OwnedHandle::from_raw(raw)?;
    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(handle.raw(), &mut preparsed) }.as_bool() {
        return None;
    }
    let mut caps = HIDP_CAPS::default();
    let caps_ok = unsafe { HidP_GetCaps(preparsed, &mut caps) } == HIDP_STATUS_SUCCESS;
    let found = if caps_ok {
        search_value_caps(preparsed, HidP_Feature, caps.NumberFeatureValueCaps, true)
            .or_else(|| search_value_caps(preparsed, HidP_Input, caps.NumberInputValueCaps, false))
    } else {
        None
    };
    unsafe {
        let _ = HidD_FreePreparsedData(preparsed);
    }
    found
}

fn search_value_caps(
    preparsed: PHIDP_PREPARSED_DATA,
    report_type: HIDP_REPORT_TYPE,
    count: u16,
    is_feature: bool,
) -> Option<HidBatteryValueCap> {
    if count == 0 || count > 256 {
        return None;
    }
    let mut len = count;
    let mut value_caps = vec![HIDP_VALUE_CAPS::default(); count as usize];
    let status = unsafe {
        HidP_GetValueCaps(
            report_type,
            value_caps.as_mut_ptr(),
            &mut len,
            preparsed,
        )
    };
    if status != HIDP_STATUS_SUCCESS {
        return None;
    }
    for cap in &value_caps[..len as usize] {
        let up = cap.UsagePage;
        // Standard HID Battery usages:
        // 0x0006:0x0020 = Generic Device Controls -> Battery Strength
        // 0x0085:0x0066 = Battery System -> RemainingCapacity
        let target_usage = match up {
            0x0006 => 0x0020u16,
            0x0085 => 0x0066u16,
            _ => continue,
        };
        let matches = unsafe {
            if cap.IsRange.as_bool() {
                let r = cap.Anonymous.Range;
                target_usage >= r.UsageMin && target_usage <= r.UsageMax
            } else {
                cap.Anonymous.NotRange.Usage == target_usage
            }
        };
        if matches && cap.LogicalMax > cap.LogicalMin {
            return Some(HidBatteryValueCap {
                is_feature,
                report_id: cap.ReportID,
                usage_page: up,
                usage: target_usage,
                logical_min: cap.LogicalMin,
                logical_max: cap.LogicalMax,
            });
        }
    }
    None
}

/// Extracts an unsigned HID usage value from a raw Feature or Input report using Windows HID parser.
pub fn extract_hid_usage_value(
    path: &str,
    cap: &HidBatteryValueCap,
    report: &[u8],
) -> Option<u32> {
    let wide = to_wide_null(path);
    let raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?
    };
    let handle = OwnedHandle::from_raw(raw)?;
    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(handle.raw(), &mut preparsed) }.as_bool() {
        return None;
    }
    let report_type = if cap.is_feature {
        HidP_Feature
    } else {
        HidP_Input
    };
    let mut value = 0u32;
    let status = unsafe {
        HidP_GetUsageValue(
            report_type,
            cap.usage_page,
            0,
            cap.usage,
            &mut value,
            preparsed,
            report,
        )
    };
    unsafe {
        let _ = HidD_FreePreparsedData(preparsed);
    }
    if status == HIDP_STATUS_SUCCESS {
        Some(value)
    } else {
        None
    }
}
