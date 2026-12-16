use crossbeam_channel::Sender;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::SystemTime;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::XboxController::{
    BATTERY_DEVTYPE_GAMEPAD, BATTERY_LEVEL_EMPTY, BATTERY_LEVEL_FULL, BATTERY_LEVEL_LOW,
    BATTERY_LEVEL_MEDIUM, BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_WIRED, XINPUT_BATTERY_INFORMATION,
};

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidHandle};
use crate::win32::raii::{to_wide_null, OwnedLibrary};

const SONY_VID: u16 = 0x054C;
const PID_DUALSENSE: u16 = 0x0CE6;
const PID_DUALSENSE_EDGE: u16 = 0x0DF2;
const PID_DUALSHOCK4_V1: u16 = 0x05C4;
const PID_DUALSHOCK4_V2: u16 = 0x09CC;
const PID_DUALSHOCK4_ADAPTOR: u16 = 0x0BA0;

const NINTENDO_VID: u16 = 0x057E;
const PID_SWITCH_JOYCON_L: u16 = 0x2006;
const PID_SWITCH_JOYCON_R: u16 = 0x2007;
const PID_SWITCH_PRO: u16 = 0x2009;
const PID_SWITCH_GRIP: u16 = 0x200E;
const PID_SWITCH_SNES: u16 = 0x2017;
const PID_SWITCH_N64: u16 = 0x2019;

type XInputGetBatteryInfoFn =
    unsafe extern "system" fn(u32, u8, *mut XINPUT_BATTERY_INFORMATION) -> u32;

struct XInputLoader {
    _lib: OwnedLibrary,
    func: XInputGetBatteryInfoFn,
}

unsafe impl Send for XInputLoader {}

impl XInputLoader {
    fn try_load() -> Option<Self> {
        for dll in ["xinput1_4.dll", "xinput9_1_0.dll"] {
            let wide = to_wide_null(dll);
            let Ok(raw) = (unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }) else {
                continue;
            };
            let Some(lib) = OwnedLibrary::from_raw(raw) else {
                continue;
            };
            let proc_name = b"XInputGetBatteryInformation\0";
            if let Some(proc) = unsafe { GetProcAddress(lib.raw(), PCSTR(proc_name.as_ptr())) } {
                let func: XInputGetBatteryInfoFn = unsafe { std::mem::transmute(proc) };
                return Some(Self { _lib: lib, func });
            }
        }
        None
    }

    fn get_battery(&self, index: u32) -> Option<XINPUT_BATTERY_INFORMATION> {
        let mut info = XINPUT_BATTERY_INFORMATION::default();
        let ret = unsafe { (self.func)(index, BATTERY_DEVTYPE_GAMEPAD.0, &mut info) };
        if ret == 0 {
            Some(info)
        } else {
            None
        }
    }
}

pub struct GamepadProvider {
    xinput: Option<XInputLoader>,
    seen_ids: HashSet<DeviceId>,
}

impl GamepadProvider {
    pub fn new() -> Self {
        Self {
            xinput: XInputLoader::try_load(),
            seen_ids: HashSet::new(),
        }
    }
}

impl BatteryProvider for GamepadProvider {
    fn name(&self) -> &'static str {
        "GamepadProvider"
    }

    fn start(
        &mut self,
        _tx: Sender<ProviderEvent>,
        _shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let mut current = HashSet::new();
        let now = SystemTime::now();

        // 1. Xbox controllers (slots 0..=3) via XInput.
        if let Some(ref xinput) = self.xinput {
            for slot in 0..4u32 {
                if let Some(info) = xinput.get_battery(slot) {
                    if info.BatteryType == BATTERY_TYPE_DISCONNECTED {
                        continue;
                    }
                    let id = DeviceId::new(format!("pad:xinput:{slot}"));
                    let (level, charging) =
                        map_xinput_battery(info.BatteryType.0, info.BatteryLevel.0);
                    current.insert(id.clone());
                    self.seen_ids.insert(id.clone());
                    let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                        id,
                        name: format!("Xbox 控制器 #{}", slot + 1),
                        level: Some(level),
                        charging,
                        is_connected: true,
                        is_sleeping: false,
                        protocol: DeviceProtocol::Gamepad,
                        category: Some(DeviceCategory::Gamepad),
                        timestamp: now,
                    }));
                }
            }
        }

        // 2. PlayStation DualSense / DualShock 4 & Nintendo Switch Pro / Joy-Con via HID Input Reports.
        for dev in enumerate_hid_devices() {
            // Gamepad / Joystick top-level collection is UsagePage 0x0001, Usage 0x0005 or 0x0004.
            if dev.usage_page != 0x0001 || (dev.usage != 0x0005 && dev.usage != 0x0004) {
                continue;
            }

            if dev.vid == SONY_VID {
                let kind = match dev.pid {
                    PID_DUALSENSE => Some(("PS5 DualSense", true)),
                    PID_DUALSENSE_EDGE => Some(("PS5 DualSense Edge", true)),
                    PID_DUALSHOCK4_V1 | PID_DUALSHOCK4_V2 => Some(("PS4 DualShock 4", false)),
                    PID_DUALSHOCK4_ADAPTOR => Some(("PS4 DualShock 4 Wireless", false)),
                    _ => None,
                };
                let Some((label, is_dualsense)) = kind else {
                    continue;
                };

                if let Some((level, charging)) = read_playstation_battery(&dev, is_dualsense) {
                    let id = DeviceId::new(format!("pad:sony:{:04x}", dev.pid));
                    current.insert(id.clone());
                    self.seen_ids.insert(id.clone());
                    let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                        id,
                        name: label.to_string(),
                        level: Some(level),
                        charging,
                        is_connected: true,
                        is_sleeping: false,
                        protocol: DeviceProtocol::Gamepad,
                        category: Some(DeviceCategory::Gamepad),
                        timestamp: now,
                    }));
                }
            } else if dev.vid == NINTENDO_VID {
                let label = match dev.pid {
                    PID_SWITCH_PRO => Some("Switch Pro Controller"),
                    PID_SWITCH_JOYCON_L => Some("Switch Joy-Con (L)"),
                    PID_SWITCH_JOYCON_R => Some("Switch Joy-Con (R)"),
                    PID_SWITCH_GRIP => Some("Switch Charging Grip"),
                    PID_SWITCH_SNES => Some("Switch SNES Controller"),
                    PID_SWITCH_N64 => Some("Switch N64 Controller"),
                    _ => None,
                };
                let Some(label) = label else {
                    continue;
                };

                if let Some((level, charging)) = read_nintendo_switch_battery(&dev) {
                    let id = DeviceId::new(format!("pad:nintendo:{:04x}", dev.pid));
                    current.insert(id.clone());
                    self.seen_ids.insert(id.clone());
                    let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                        id,
                        name: label.to_string(),
                        level: Some(level),
                        charging,
                        is_connected: true,
                        is_sleeping: false,
                        protocol: DeviceProtocol::Gamepad,
                        category: Some(DeviceCategory::Gamepad),
                        timestamp: now,
                    }));
                }
            }
        }

        for old in &self.seen_ids {
            if !current.contains(old) {
                let _ = tx.send(ProviderEvent::MarkDisconnected { id: old.clone() });
            }
        }

        Ok(())
    }

    fn shutdown(&mut self) {}
}

pub fn map_xinput_battery(battery_type: u8, battery_level: u8) -> (u8, ChargingState) {
    if battery_type == BATTERY_TYPE_WIRED.0 {
        return (100, ChargingState::Charging);
    }
    let level = if battery_level == BATTERY_LEVEL_FULL.0 {
        100
    } else if battery_level == BATTERY_LEVEL_MEDIUM.0 {
        60
    } else if battery_level == BATTERY_LEVEL_LOW.0 {
        25
    } else if battery_level == BATTERY_LEVEL_EMPTY.0 {
        5
    } else {
        50
    };
    (level, ChargingState::Discharging)
}

fn read_playstation_battery(dev: &HidDeviceInfo, is_dualsense: bool) -> Option<(u8, ChargingState)> {
    let handle = HidHandle::open_read_only(&dev.path).ok()?;
    let mut buf = vec![0u8; dev.input_report_len.max(78)];
    let n = handle.read_report(&mut buf, 120, None).ok()?;

    let parse = |slice: &[u8]| {
        if is_dualsense {
            parse_dualsense_report(slice)
        } else {
            parse_dualshock4_report(slice)
        }
    };

    // Over Bluetooth, DualSense/DS4 default to short Report 0x01 without battery telemetry until
    // the host reads a calibration Feature Report (0x05 for DualSense, 0x02 for DS4).
    let is_bt_short = dev.input_report_len >= 78 && buf[0] == 0x01;
    if !is_bt_short {
        if let Some(res) = parse(&buf[..n]) {
            return Some(res);
        }
    }

    if dev.feature_report_len >= 37 {
        let mut fbuf = vec![0u8; dev.feature_report_len];
        fbuf[0] = if is_dualsense { 0x05 } else { 0x02 };
        if handle.get_feature(&mut fbuf).is_ok() {
            for _ in 0..3 {
                if let Ok(n2) = handle.read_report(&mut buf, 120, None) {
                    if let Some(res) = parse(&buf[..n2]) {
                        return Some(res);
                    }
                }
            }
        }
    }

    None
}

fn read_nintendo_switch_battery(dev: &HidDeviceInfo) -> Option<(u8, ChargingState)> {
    let handle = HidHandle::open_read_only(&dev.path).ok()?;
    let mut buf = vec![0u8; dev.input_report_len.max(64)];
    for _ in 0..3 {
        let n = handle.read_report(&mut buf, 120, None).ok()?;
        if let Some(res) = parse_nintendo_switch_report(&buf[..n]) {
            return Some(res);
        }
    }
    None
}

/// Parses Nintendo Switch Pro Controller & Joy-Con HID Input Reports (0x21, 0x30, 0x31, 0x32, 0x33).
/// Byte 2 (`bat_con`):
/// - Bits 7..5 (`(b & 0xE0) >> 5`): battery tier (4=Full 100%, 3=Medium 75%, 2=Low 50%, 1=Critical 25%, 0=Empty 5%)
/// - Bit 4 (`0x10`): charging flag
/// - Bit 0 (`0x01`): external USB / rail power
pub fn parse_nintendo_switch_report(report: &[u8]) -> Option<(u8, ChargingState)> {
    if report.len() < 3 {
        return None;
    }
    if !matches!(report[0], 0x21 | 0x30 | 0x31 | 0x32 | 0x33) {
        return None;
    }
    let bat_con = report[2];
    let tier = (bat_con & 0xE0) >> 5;
    let charging_flag = (bat_con & 0x10) != 0;
    let external_power = (bat_con & 0x01) != 0;

    let pct = match tier {
        4..=7 => 100,
        3 => 75,
        2 => 50,
        1 => 25,
        _ => 5,
    };

    let charging = if charging_flag {
        if tier >= 4 {
            ChargingState::Full
        } else {
            ChargingState::Charging
        }
    } else if external_power && tier >= 4 {
        ChargingState::Full
    } else {
        ChargingState::Discharging
    };

    Some((pct, charging))
}

/// Parses PS5 DualSense HID Input Report (USB Report 0x01 or Bluetooth Report 0x31).
pub fn parse_dualsense_report(report: &[u8]) -> Option<(u8, ChargingState)> {
    let status_byte = match *report.first()? {
        0x01 => *report.get(53)?, // USB report
        0x31 => *report.get(54)?, // Bluetooth full report
        _ => return None,
    };
    let raw_level = (status_byte & 0x0F).min(10);
    let state_nibble = (status_byte >> 4) & 0x0F;
    let charging = match state_nibble {
        0x00 => ChargingState::Discharging,
        0x01 => ChargingState::Charging,
        0x02 => ChargingState::Full,
        _ => ChargingState::Unknown,
    };
    let pct = if charging == ChargingState::Full {
        100
    } else {
        ((raw_level as u16 * 100) / 10).min(100) as u8
    };
    Some((pct, charging))
}

/// Parses PS4 DualShock 4 HID Input Report (USB Report 0x01 or Bluetooth Report 0x11).
pub fn parse_dualshock4_report(report: &[u8]) -> Option<(u8, ChargingState)> {
    let status_byte = match *report.first()? {
        0x01 => *report.get(30)?, // USB report
        0x11 => *report.get(32)?, // Bluetooth full report
        _ => return None,
    };
    let raw_level = (status_byte & 0x0F).min(10);
    let cable_connected = (status_byte & 0x10) != 0;
    let charging = if cable_connected {
        if raw_level >= 10 {
            ChargingState::Full
        } else {
            ChargingState::Charging
        }
    } else {
        ChargingState::Discharging
    };
    let pct = ((raw_level as u16 * 100) / 10).min(100) as u8;
    Some((pct, charging))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dualsense_usb_and_bluetooth() {
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        usb[53] = 0x17; // charging (1), level 7 -> 70%
        assert_eq!(
            parse_dualsense_report(&usb),
            Some((70, ChargingState::Charging))
        );

        let mut bt = vec![0u8; 78];
        bt[0] = 0x31;
        bt[54] = 0x04; // discharging (0), level 4 -> 40%
        assert_eq!(
            parse_dualsense_report(&bt),
            Some((40, ChargingState::Discharging))
        );
    }

    #[test]
    fn parse_dualshock4_usb_and_bluetooth() {
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        usb[30] = 0x1A; // cable connected + level 10 -> Full 100%
        assert_eq!(
            parse_dualshock4_report(&usb),
            Some((100, ChargingState::Full))
        );

        let mut bt = vec![0u8; 78];
        bt[0] = 0x11;
        bt[32] = 0x03; // battery 3 -> 30% discharging
        assert_eq!(
            parse_dualshock4_report(&bt),
            Some((30, ChargingState::Discharging))
        );
    }

    #[test]
    fn xinput_battery_level_mapping() {
        assert_eq!(
            map_xinput_battery(BATTERY_TYPE_WIRED.0, BATTERY_LEVEL_EMPTY.0),
            (100, ChargingState::Charging)
        );
        assert_eq!(
            map_xinput_battery(2, BATTERY_LEVEL_LOW.0),
            (25, ChargingState::Discharging)
        );
    }

    #[test]
    fn parse_nintendo_switch_pro_and_joycon() {
        // Report 0x30, timer 0x12, bat_con 0x80 (tier 4 = 100%, discharging)
        assert_eq!(
            parse_nintendo_switch_report(&[0x30, 0x12, 0x80]),
            Some((100, ChargingState::Discharging))
        );
        // bat_con 0x51 (tier 2 = 50%, charging bit 0x10 + external power 0x01)
        assert_eq!(
            parse_nintendo_switch_report(&[0x30, 0x12, 0x51]),
            Some((50, ChargingState::Charging))
        );
        // bat_con 0x81 (tier 4 = 100%, external power = Full)
        assert_eq!(
            parse_nintendo_switch_report(&[0x21, 0x00, 0x81]),
            Some((100, ChargingState::Full))
        );
        // Simple report 0x3F has no battery telemetry
        assert_eq!(parse_nintendo_switch_report(&[0x3F, 0x00, 0x80]), None);
    }
}
