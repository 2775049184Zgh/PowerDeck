use std::time::SystemTime;

use super::model::{
    ChargingState, CustomHidRule, DeviceCategory, DeviceId, DeviceProtocol, DisplayMode, IconStyle,
};

#[derive(Debug, Clone)]
pub struct DeviceReading {
    pub id: DeviceId,
    pub name: String,
    pub level: Option<u8>,
    pub charging: ChargingState,
    pub is_connected: bool,
    pub is_sleeping: bool,
    pub protocol: DeviceProtocol,
    pub category: Option<DeviceCategory>,
    pub timestamp: SystemTime,
}

#[derive(Debug, Clone)]
pub enum ProviderEvent {
    /// Fresh battery reading from a device.
    Reading(DeviceReading),
    /// Device failed to respond to HID query (enter sleep retention without clearing level).
    MarkSleeping { id: DeviceId },
    /// Device disconnected cleanly.
    MarkDisconnected { id: DeviceId },
}

#[derive(Debug, Clone)]
pub enum SystemEvent {
    SessionLocked,
    SessionUnlocked,
    PowerSuspend,
    PowerResume,
    DeviceArrivalOrRemoval,
}

#[derive(Debug, Clone)]
pub enum UiCommand {
    RefreshNow,
    SetDisplayMode(DisplayMode),
    SetIconStyle(IconStyle),
    SetPinnedDevice(Option<DeviceId>),
    SetDeviceHidden { id: DeviceId, hidden: bool },
    RenameDevice { id: DeviceId, alias: Option<String> },
    SetDeviceCategory { id: DeviceId, category: Option<DeviceCategory> },
    SetLowBatteryThreshold(u8),
    SetAutostart(bool),
    SetTaskbarBarEnabled(bool),
    SetTaskbarShowAll(bool),
    SetTaskbarOffsetX(i32),
    SetBleGattEnabled(bool),
    AddCustomHidRule(CustomHidRule),
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct ProbeCandidate {
    pub device_name: String,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub report_id: u8,
    pub byte_offset: usize,
    pub bitmask: u8,
    pub current_raw: u8,
    pub suggested_scale_max: u8,
    pub change_count: u32,
}

impl ProbeCandidate {
    pub fn estimated_percent(&self) -> u8 {
        let scale = self.suggested_scale_max.max(1);
        ((self.current_raw as u32 * 100) / scale as u32).min(100) as u8
    }

    pub fn to_rule(&self, custom_name: String) -> CustomHidRule {
        CustomHidRule {
            name: custom_name,
            vid: self.vid,
            pid: self.pid,
            usage_page: self.usage_page,
            report_id: self.report_id,
            byte_offset: self.byte_offset,
            bitmask: self.bitmask,
            scale_max: self.suggested_scale_max,
            charging_byte_offset: None,
            charging_bitmask: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ProbeEvent {
    Started { device_count: usize },
    Tick { remaining_secs: u32, candidates: Vec<ProbeCandidate> },
    Finished { candidates: Vec<ProbeCandidate> },
    Error(String),
}
