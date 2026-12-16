use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::SystemTime;

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidHandle};

const CORSAIR_VID: u16 = 0x1B1C;
const CORSAIR_CMD_REPORT_ID: u8 = 0xC9;
const CORSAIR_CMD_BATTERY: u8 = 0x64;

#[derive(Debug, Clone, Copy)]
struct CorsairHeadsetSpec {
    pid: u16,
    name: &'static str,
}

/// Verified Corsair wireless headsets using the Void / HS70 HID battery status protocol (HeadsetControl).
const CORSAIR_VOID_SPECS: &[CorsairHeadsetSpec] = &[
    CorsairHeadsetSpec { pid: 0x1B27, name: "Corsair Void Wireless" },
    CorsairHeadsetSpec { pid: 0x0A14, name: "Corsair Void Pro Wireless" },
    CorsairHeadsetSpec { pid: 0x0A16, name: "Corsair Void Pro Wireless" },
    CorsairHeadsetSpec { pid: 0x0A1A, name: "Corsair Void Pro Wireless" },
    CorsairHeadsetSpec { pid: 0x0A2B, name: "Corsair Void Pro Wireless" },
    CorsairHeadsetSpec { pid: 0x0A55, name: "Corsair Void Elite Wireless" },
    CorsairHeadsetSpec { pid: 0x0A51, name: "Corsair Void Elite Wireless" },
    CorsairHeadsetSpec { pid: 0x0A38, name: "Corsair HS70 Wireless" },
    CorsairHeadsetSpec { pid: 0x0A4F, name: "Corsair HS70 Pro Wireless" },
];

/// Native HID battery provider for Corsair Void / Void Pro / Void Elite / HS70 wireless headsets (VID 0x1B1C).
pub struct CorsairHidProvider {
    seen_ids: HashSet<DeviceId>,
}

impl CorsairHidProvider {
    pub fn new() -> Self {
        Self {
            seen_ids: HashSet::new(),
        }
    }
}

impl BatteryProvider for CorsairHidProvider {
    fn name(&self) -> &'static str {
        "CorsairHidProvider"
    }

    fn start(
        &mut self,
        _tx: Sender<ProviderEvent>,
        _shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let grouped = find_corsair_endpoints();
        let mut present_ids = HashSet::new();
        let now = SystemTime::now();

        for (spec, endpoints) in grouped {
            let dev_id = DeviceId::new(format!("corsair:{:04x}", spec.pid));
            present_ids.insert(dev_id.clone());

            let mut read_ok = false;
            let mut saw_offline = false;

            for ep in &endpoints {
                match query_corsair_endpoint(ep) {
                    CorsairQueryResult::Reading(level, charging) => {
                        self.seen_ids.insert(dev_id.clone());
                        let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                            id: dev_id.clone(),
                            name: spec.name.to_string(),
                            level: Some(level),
                            charging,
                            is_connected: true,
                            is_sleeping: false,
                            protocol: DeviceProtocol::Hid24G,
                            category: Some(DeviceCategory::Headset),
                            timestamp: now,
                        }));
                        read_ok = true;
                        break;
                    }
                    CorsairQueryResult::HeadsetOffline => {
                        saw_offline = true;
                    }
                    CorsairQueryResult::NotSupported => {}
                }
            }

            if !read_ok && saw_offline && self.seen_ids.contains(&dev_id) {
                let _ = tx.send(ProviderEvent::MarkSleeping { id: dev_id });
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

fn find_corsair_endpoints() -> Vec<(CorsairHeadsetSpec, Vec<HidDeviceInfo>)> {
    let mut by_pid: HashMap<u16, (CorsairHeadsetSpec, Vec<HidDeviceInfo>)> = HashMap::new();
    for dev in enumerate_hid_devices() {
        if dev.vid != CORSAIR_VID || dev.usage_page < 0xFF00 {
            continue;
        }
        if dev.output_report_len < 2 || dev.input_report_len < 5 {
            continue;
        }
        let Some(spec) = CORSAIR_VOID_SPECS.iter().copied().find(|s| s.pid == dev.pid) else {
            continue;
        };
        by_pid
            .entry(dev.pid)
            .or_insert_with(|| (spec, Vec::new()))
            .1
            .push(dev);
    }
    by_pid.into_values().collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum CorsairQueryResult {
    Reading(u8, ChargingState),
    HeadsetOffline,
    NotSupported,
}

fn query_corsair_endpoint(ep: &HidDeviceInfo) -> CorsairQueryResult {
    let Ok(handle) = HidHandle::open_read_write(&ep.path) else {
        return CorsairQueryResult::NotSupported;
    };

    let mut req = vec![0u8; ep.output_report_len.max(64)];
    req[0] = CORSAIR_CMD_REPORT_ID;
    req[1] = CORSAIR_CMD_BATTERY;

    if handle.write_report(&req, 150).is_err() {
        return CorsairQueryResult::NotSupported;
    }

    let mut buf = vec![0u8; ep.input_report_len.max(64)];
    for _ in 0..3 {
        let Ok(n) = handle.read_report(&mut buf, 180, None) else {
            return CorsairQueryResult::NotSupported;
        };
        let parsed = parse_corsair_void_response(&buf[..n]);
        if parsed != CorsairQueryResult::NotSupported {
            return parsed;
        }
    }
    CorsairQueryResult::NotSupported
}

/// Parses Corsair Void / HS70 battery status response:
/// - `[0]`: `100` (`0x64`)
/// - `[2]`: battery level in low 7 bits (`0..=100`); bit 7 (`0x80`) indicates mic boom raised
/// - `[4]`: state (`0` = disconnected/off, `1` = discharging, `4` / `5` = charging)
pub fn parse_corsair_void_response(raw: &[u8]) -> CorsairQueryResult {
    let data = if raw.first() == Some(&0x00) && raw.get(1) == Some(&CORSAIR_CMD_BATTERY) {
        &raw[1..]
    } else if raw.first() == Some(&CORSAIR_CMD_BATTERY) {
        raw
    } else {
        return CorsairQueryResult::NotSupported;
    };

    if data.len() < 5 {
        return CorsairQueryResult::NotSupported;
    }

    let status = data[4];
    let level = data[2] & 0x7F; // Mask off 0x80 mic-up bit

    match status {
        0 => CorsairQueryResult::HeadsetOffline,
        1 => {
            if level > 100 {
                CorsairQueryResult::NotSupported
            } else {
                CorsairQueryResult::Reading(level, ChargingState::Discharging)
            }
        }
        4 | 5 => {
            let pct = level.min(100);
            let chg = if pct >= 100 {
                ChargingState::Full
            } else {
                ChargingState::Charging
            };
            CorsairQueryResult::Reading(pct, chg)
        }
        _ => CorsairQueryResult::NotSupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_corsair_void_discharging_charging_and_mic_flag() {
        // Mic boom up (0x80) | 72% = 0xC8, discharging (1)
        assert_eq!(
            parse_corsair_void_response(&[0x64, 0x00, 0x80 | 72, 0x00, 0x01]),
            CorsairQueryResult::Reading(72, ChargingState::Discharging)
        );
        // Charging (4) at 90%
        assert_eq!(
            parse_corsair_void_response(&[0x00, 0x64, 0x00, 90, 0x00, 0x04]),
            CorsairQueryResult::Reading(90, ChargingState::Charging)
        );
        // Full (5) at 100%
        assert_eq!(
            parse_corsair_void_response(&[0x64, 0x00, 100, 0x00, 0x05]),
            CorsairQueryResult::Reading(100, ChargingState::Full)
        );
        // Offline (0)
        assert_eq!(
            parse_corsair_void_response(&[0x64, 0x00, 0x00, 0x00, 0x00]),
            CorsairQueryResult::HeadsetOffline
        );
    }
}
