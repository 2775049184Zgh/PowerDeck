use crossbeam_channel::Sender;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::SystemTime;

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{
    enumerate_hid_devices, extract_hid_usage_value, find_standard_battery_cap, HidBatteryValueCap,
    HidDeviceInfo, HidHandle,
};

/// Vendors already handled by dedicated native providers (avoid duplicate device cards).
const DEDICATED_VENDOR_IDS: &[u16] = &[
    0x046D, // Logitech (LogitechHidProvider)
    0x1532, // Razer (RazerHidProvider)
    0x24AE, // Rapoo (RapooHidProvider)
    0x054C, // Sony PlayStation (GamepadProvider)
    0x057E, // Nintendo Switch (GamepadProvider)
    0x1038, // SteelSeries (SteelSeriesHidProvider)
    0x1B1C, // Corsair (CorsairHidProvider)
];

/// Universal standards-based HID battery provider using Windows HID descriptor inspection
/// (`HidP_GetValueCaps` + `HidP_GetUsageValue`).
///
/// Automatically supports any USB / 2.4G wireless peripheral conforming to USB-IF HID standards:
/// - UsagePage `0x0006` (Generic Device Controls), Usage `0x0020` (Battery Strength)
/// - UsagePage `0x0085` (Battery System), Usage `0x0066` (RemainingCapacity) on non-UPS peripherals
///
/// Covers compliant devices from Microsoft / Surface, Keychron, NuPhy, Apple Magic (HID),
/// Dell, HP, Lenovo, Wacom, HyperX, Jabra, ASUS, etc. without any hardcoded PID lists.
pub struct StandardHidBatteryProvider {
    seen_ids: HashSet<DeviceId>,
}

impl StandardHidBatteryProvider {
    pub fn new() -> Self {
        Self {
            seen_ids: HashSet::new(),
        }
    }
}

impl BatteryProvider for StandardHidBatteryProvider {
    fn name(&self) -> &'static str {
        "StandardHidBatteryProvider"
    }

    fn start(
        &mut self,
        _tx: Sender<ProviderEvent>,
        _shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let now = SystemTime::now();
        let mut present_ids = HashSet::new();

        for dev in enumerate_hid_devices() {
            if !is_eligible_standard_hid(&dev) {
                continue;
            }
            let Some(cap) = find_standard_battery_cap(&dev.path) else {
                continue;
            };

            let id = DeviceId::new(format!(
                "hid-std:{:04x}:{:04x}:{:02x}",
                dev.vid, dev.pid, cap.report_id
            ));
            if !present_ids.insert(id.clone()) {
                continue;
            }

            if let Some(level) = read_standard_hid_battery(&dev, &cap) {
                self.seen_ids.insert(id.clone());
                let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                    id,
                    name: dev.display_name(),
                    level: Some(level),
                    charging: ChargingState::Unknown,
                    is_connected: true,
                    is_sleeping: false,
                    protocol: DeviceProtocol::Hid24G,
                    category: None,
                    timestamp: now,
                }));
            } else if self.seen_ids.contains(&id) {
                let _ = tx.send(ProviderEvent::MarkSleeping { id });
            }
        }

        for old_id in &self.seen_ids {
            if !present_ids.contains(old_id) {
                let _ = tx.send(ProviderEvent::MarkDisconnected { id: old_id.clone() });
            }
        }

        Ok(())
    }

    fn shutdown(&mut self) {}
}

fn is_eligible_standard_hid(dev: &HidDeviceInfo) -> bool {
    if DEDICATED_VENDOR_IDS.contains(&dev.vid) {
        return false;
    }
    // Skip desktop UPS Power Device top-level collections (0x0084) so system UPS units are not mixed with peripherals.
    if dev.usage_page == 0x0084 {
        return false;
    }
    // Skip Bluetooth HID nodes already tracked by BluetoothPnpProvider to avoid duplicate entries.
    let lower_path = dev.path.to_lowercase();
    if lower_path.contains("bthle") || lower_path.contains("bthenum") || lower_path.contains("{00001812-") {
        return false;
    }
    dev.feature_report_len >= 2 || dev.input_report_len >= 2
}

fn read_standard_hid_battery(dev: &HidDeviceInfo, cap: &HidBatteryValueCap) -> Option<u8> {
    let handle = HidHandle::open_read_only(&dev.path).ok()?;
    let report = if cap.is_feature {
        if dev.feature_report_len < 2 {
            return None;
        }
        let mut buf = vec![0u8; dev.feature_report_len];
        buf[0] = cap.report_id;
        handle.get_feature(&mut buf).ok()?;
        buf
    } else {
        if dev.input_report_len < 2 {
            return None;
        }
        let mut buf = vec![0u8; dev.input_report_len];
        let n = handle.read_report(&mut buf, 120, None).ok()?;
        if cap.report_id != 0 && buf.first().copied() != Some(cap.report_id) {
            return None;
        }
        buf[..n].to_vec()
    };

    let raw = extract_hid_usage_value(&dev.path, cap, &report)?;
    scale_hid_battery_value(raw, cap.logical_min, cap.logical_max)
}

/// Scales a raw HID logical value into 0..=100% using the descriptor's LogicalMin..=LogicalMax.
pub fn scale_hid_battery_value(raw: u32, logical_min: i32, logical_max: i32) -> Option<u8> {
    if logical_max <= logical_min {
        return None;
    }
    let val = raw as i64;
    let min = logical_min as i64;
    let max = logical_max as i64;
    if val < min || val > max {
        return None;
    }
    let span = (max - min) as u64;
    let offset = (val - min) as u64;
    let pct = ((offset * 100 + span / 2) / span).min(100) as u8;
    Some(pct)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_standard_hid_battery_ranges() {
        assert_eq!(scale_hid_battery_value(75, 0, 100), Some(75));
        assert_eq!(scale_hid_battery_value(128, 0, 255), Some(50));
        assert_eq!(scale_hid_battery_value(3, 0, 4), Some(75));
        assert_eq!(scale_hid_battery_value(101, 0, 100), None);
        assert_eq!(scale_hid_battery_value(50, 100, 100), None);
    }
}
