use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidHandle};

const RAZER_VID: u16 = 0x1532;
const RAZER_REPORT_PAYLOAD_LEN: usize = 90;
const RAZER_WINDOWS_FEATURE_LEN: usize = 91; // 1 byte Report ID (0x00) + 90-byte Razer packet

const CMD_CLASS_POWER: u8 = 0x07;
const CMD_GET_BATTERY_LEVEL: u8 = 0x80;
const CMD_GET_CHARGING_STATUS: u8 = 0x84;

const STATUS_NEW_COMMAND: u8 = 0x00;
const STATUS_BUSY: u8 = 0x01;
const STATUS_SUCCESS: u8 = 0x02;
const STATUS_TIMEOUT: u8 = 0x04;
const STATUS_NOT_SUPPORTED: u8 = 0x05;

#[derive(Debug, Clone, Copy)]
struct RazerDeviceSpec {
    pid: u16,
    name: &'static str,
    tx_id: u8,
    category: DeviceCategory,
}

/// Verified mainstream Razer wireless mice, keyboards & HyperPolling dongles (OpenRazer PID table).
const RAZER_WIRELESS_SPECS: &[RazerDeviceSpec] = &[
    // Viper series
    RazerDeviceSpec { pid: 0x007A, name: "Razer Viper Ultimate", tx_id: 0x3F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x007B, name: "Razer Viper Ultimate", tx_id: 0x3F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00A3, name: "Razer Viper V2 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00A5, name: "Razer Viper V2 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B8, name: "Razer Viper V3 HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00BF, name: "Razer Viper V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00C0, name: "Razer Viper V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B9, name: "Razer Viper Mini SE", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00BA, name: "Razer Viper Mini SE", tx_id: 0x1F, category: DeviceCategory::Mouse },
    // DeathAdder series
    RazerDeviceSpec { pid: 0x007C, name: "Razer DeathAdder V2 Pro", tx_id: 0x3F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x007D, name: "Razer DeathAdder V2 Pro", tx_id: 0x3F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x009C, name: "Razer DeathAdder V2 X HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B4, name: "Razer DeathAdder V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B6, name: "Razer DeathAdder V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00C1, name: "Razer DeathAdder V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00C2, name: "Razer DeathAdder V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00C4, name: "Razer DeathAdder V3 HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00C5, name: "Razer DeathAdder V3 HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    // Basilisk series
    RazerDeviceSpec { pid: 0x0083, name: "Razer Basilisk X HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x0086, name: "Razer Basilisk Ultimate", tx_id: 0x3F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x0088, name: "Razer Basilisk Ultimate", tx_id: 0x3F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00A8, name: "Razer Basilisk V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00AA, name: "Razer Basilisk V3 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00AB, name: "Razer Basilisk V3 X HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    // Orochi / Cobra / Naga / Pro Click / HyperPolling Dongle
    RazerDeviceSpec { pid: 0x0094, name: "Razer Orochi V2", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00AF, name: "Razer Cobra Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B0, name: "Razer Cobra Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x008F, name: "Razer Naga Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x0090, name: "Razer Naga Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00A7, name: "Razer Naga V2 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00A9, name: "Razer Naga V2 Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B3, name: "Razer Naga V2 HyperSpeed", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x0077, name: "Razer Pro Click", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x0080, name: "Razer Pro Click", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x009A, name: "Razer Pro Click Mini", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B2, name: "Razer HyperPolling Dongle", tx_id: 0x1F, category: DeviceCategory::Mouse },
    RazerDeviceSpec { pid: 0x00B7, name: "Razer Mouse Dock Pro", tx_id: 0x1F, category: DeviceCategory::Mouse },
    // Wireless Keyboards
    RazerDeviceSpec { pid: 0x025A, name: "Razer BlackWidow V3 Pro", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x025C, name: "Razer BlackWidow V3 Pro", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0258, name: "Razer BlackWidow V3 Mini", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0271, name: "Razer BlackWidow V3 Mini", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0290, name: "Razer DeathStalker V2 Pro", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0292, name: "Razer DeathStalker V2 Pro", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0296, name: "Razer DeathStalker V2 Pro TKL", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0298, name: "Razer DeathStalker V2 Pro TKL", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0260, name: "Razer Pro Type Ultra", tx_id: 0x1F, category: DeviceCategory::Keyboard },
    RazerDeviceSpec { pid: 0x0261, name: "Razer Pro Type Ultra", tx_id: 0x1F, category: DeviceCategory::Keyboard },
];

/// Native HID Feature Report battery provider for mainstream Razer 2.4G wireless mice & keyboards
/// (VID 0x1532) using the 90-byte OpenRazer power management protocol (Class 0x07, Cmd 0x80/0x84).
pub struct RazerHidProvider {
    seen_ids: HashSet<DeviceId>,
}

impl RazerHidProvider {
    pub fn new() -> Self {
        Self {
            seen_ids: HashSet::new(),
        }
    }
}

impl BatteryProvider for RazerHidProvider {
    fn name(&self) -> &'static str {
        "RazerHidProvider"
    }

    fn start(
        &mut self,
        _tx: Sender<ProviderEvent>,
        _shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let grouped = find_razer_feature_endpoints();
        let mut present_ids = HashSet::new();
        let now = SystemTime::now();

        for (spec, endpoints) in grouped {
            let dev_id = DeviceId::new(format!("razer:{:04x}", spec.pid));
            present_ids.insert(dev_id.clone());

            let mut read_ok = false;
            let mut saw_sleep = false;

            for ep in &endpoints {
                match query_razer_endpoint(ep, spec.tx_id) {
                    RazerQueryResult::Reading(level, charging) => {
                        let name = ep
                            .product_name
                            .as_deref()
                            .filter(|s| !s.trim().is_empty() && !s.to_lowercase().contains("dongle"))
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| spec.name.to_string());
                        self.seen_ids.insert(dev_id.clone());
                        let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                            id: dev_id.clone(),
                            name,
                            level: Some(level),
                            charging,
                            is_connected: true,
                            is_sleeping: false,
                            protocol: DeviceProtocol::Hid24G,
                            category: Some(spec.category),
                            timestamp: now,
                        }));
                        read_ok = true;
                        break;
                    }
                    RazerQueryResult::Sleeping => {
                        saw_sleep = true;
                    }
                    RazerQueryResult::NotSupported => {}
                }
            }

            if !read_ok && saw_sleep && self.seen_ids.contains(&dev_id) {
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

fn lookup_razer_spec(pid: u16) -> Option<RazerDeviceSpec> {
    RAZER_WIRELESS_SPECS.iter().copied().find(|s| s.pid == pid)
}

fn find_razer_feature_endpoints() -> Vec<(RazerDeviceSpec, Vec<HidDeviceInfo>)> {
    let mut by_pid: HashMap<u16, (RazerDeviceSpec, Vec<HidDeviceInfo>)> = HashMap::new();
    for dev in enumerate_hid_devices() {
        if dev.vid != RAZER_VID || dev.feature_report_len < RAZER_WINDOWS_FEATURE_LEN {
            continue;
        }
        let Some(spec) = lookup_razer_spec(dev.pid) else {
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

enum RazerQueryResult {
    Reading(u8, ChargingState),
    Sleeping,
    NotSupported,
}

fn query_razer_endpoint(ep: &HidDeviceInfo, preferred_tx_id: u8) -> RazerQueryResult {
    let Ok(handle) = HidHandle::open_read_write(&ep.path) else {
        return RazerQueryResult::NotSupported;
    };

    let alt_tx_id = if preferred_tx_id == 0x1F { 0x3F } else { 0x1F };
    for tx_id in [preferred_tx_id, alt_tx_id] {
        let bat_resp = send_razer_command(
            &handle,
            ep.feature_report_len,
            tx_id,
            CMD_CLASS_POWER,
            CMD_GET_BATTERY_LEVEL,
        );
        match bat_resp {
            RazerCmdReply::Ok(payload) => {
                let Some(raw_level) = parse_razer_battery_raw(&payload) else {
                    continue;
                };
                let charging = match send_razer_command(
                    &handle,
                    ep.feature_report_len,
                    tx_id,
                    CMD_CLASS_POWER,
                    CMD_GET_CHARGING_STATUS,
                ) {
                    RazerCmdReply::Ok(chg_payload) => parse_razer_charging_state(&chg_payload),
                    _ => ChargingState::Discharging,
                };
                // Wireless Razer devices report raw == 0 while asleep/off on the dongle.
                if raw_level == 0 && !charging.is_charging() {
                    return RazerQueryResult::Sleeping;
                }
                let pct = razer_raw_to_percent(raw_level);
                let final_charging = if charging == ChargingState::Charging && pct >= 100 {
                    ChargingState::Full
                } else {
                    charging
                };
                return RazerQueryResult::Reading(pct, final_charging);
            }
            RazerCmdReply::Sleeping => return RazerQueryResult::Sleeping,
            RazerCmdReply::Failed => continue,
        }
    }

    RazerQueryResult::NotSupported
}

enum RazerCmdReply {
    Ok([u8; RAZER_REPORT_PAYLOAD_LEN]),
    Sleeping,
    Failed,
}

fn send_razer_command(
    handle: &HidHandle,
    feature_len: usize,
    tx_id: u8,
    cmd_class: u8,
    cmd_id: u8,
) -> RazerCmdReply {
    let mut req = vec![0u8; feature_len.max(RAZER_WINDOWS_FEATURE_LEN)];
    let packet = build_razer_packet(tx_id, cmd_class, cmd_id, 0x02);
    req[0] = 0x00; // Report ID 0
    req[1..=RAZER_REPORT_PAYLOAD_LEN].copy_from_slice(&packet);

    if handle.set_feature(&req).is_err() {
        return RazerCmdReply::Failed;
    }

    // Razer firmware needs a short delay before the response is populated in the Feature buffer.
    for _ in 0..3 {
        thread::sleep(Duration::from_millis(25));
        let mut resp = vec![0u8; feature_len.max(RAZER_WINDOWS_FEATURE_LEN)];
        resp[0] = 0x00;
        if handle.get_feature(&mut resp).is_err() {
            return RazerCmdReply::Failed;
        }
        let mut payload = [0u8; RAZER_REPORT_PAYLOAD_LEN];
        payload.copy_from_slice(&resp[1..=RAZER_REPORT_PAYLOAD_LEN]);

        if payload[6] != cmd_class || payload[7] != cmd_id {
            continue;
        }
        match payload[0] {
            STATUS_SUCCESS => return RazerCmdReply::Ok(payload),
            STATUS_BUSY => continue,
            STATUS_TIMEOUT => return RazerCmdReply::Sleeping,
            STATUS_NOT_SUPPORTED => return RazerCmdReply::Failed,
            _ => return RazerCmdReply::Failed,
        }
    }

    RazerCmdReply::Sleeping
}

/// Builds a 90-byte Razer HID Feature Report payload with XOR CRC at byte 88.
pub fn build_razer_packet(
    tx_id: u8,
    cmd_class: u8,
    cmd_id: u8,
    data_size: u8,
) -> [u8; RAZER_REPORT_PAYLOAD_LEN] {
    let mut pkt = [0u8; RAZER_REPORT_PAYLOAD_LEN];
    pkt[0] = STATUS_NEW_COMMAND;
    pkt[1] = tx_id;
    pkt[2] = 0x00; // remaining_packets hi
    pkt[3] = 0x00; // remaining_packets lo
    pkt[4] = 0x00; // protocol_type
    pkt[5] = data_size;
    pkt[6] = cmd_class;
    pkt[7] = cmd_id;
    pkt[88] = compute_razer_crc(&pkt);
    pkt
}

/// XOR checksum of payload bytes 2..=87.
pub fn compute_razer_crc(payload: &[u8; RAZER_REPORT_PAYLOAD_LEN]) -> u8 {
    let mut crc = 0u8;
    for &b in &payload[2..=87] {
        crc ^= b;
    }
    crc
}

pub fn parse_razer_battery_raw(payload: &[u8; RAZER_REPORT_PAYLOAD_LEN]) -> Option<u8> {
    if payload[0] != STATUS_SUCCESS || payload[6] != CMD_CLASS_POWER || payload[7] != CMD_GET_BATTERY_LEVEL {
        return None;
    }
    Some(payload[9])
}

pub fn parse_razer_charging_state(payload: &[u8; RAZER_REPORT_PAYLOAD_LEN]) -> ChargingState {
    if payload[0] != STATUS_SUCCESS || payload[6] != CMD_CLASS_POWER || payload[7] != CMD_GET_CHARGING_STATUS {
        return ChargingState::Unknown;
    }
    match payload[9] {
        0x01 => ChargingState::Charging,
        0x00 => ChargingState::Discharging,
        _ => ChargingState::Unknown,
    }
}

pub fn razer_raw_to_percent(raw: u8) -> u8 {
    (((raw as u32) * 100 + 127) / 255).min(100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn razer_packet_crc_and_scaling() {
        let pkt = build_razer_packet(0x1F, CMD_CLASS_POWER, CMD_GET_BATTERY_LEVEL, 0x02);
        assert_eq!(pkt[1], 0x1F);
        assert_eq!(pkt[5], 0x02);
        assert_eq!(pkt[6], 0x07);
        assert_eq!(pkt[7], 0x80);
        // XOR of 0x02 ^ 0x07 ^ 0x80 = 0x85
        assert_eq!(pkt[88], 0x02 ^ 0x07 ^ 0x80);

        assert_eq!(razer_raw_to_percent(0), 0);
        assert_eq!(razer_raw_to_percent(128), 50);
        assert_eq!(razer_raw_to_percent(255), 100);
    }

    #[test]
    fn razer_battery_and_charging_response_parsing() {
        let mut bat = [0u8; RAZER_REPORT_PAYLOAD_LEN];
        bat[0] = STATUS_SUCCESS;
        bat[6] = CMD_CLASS_POWER;
        bat[7] = CMD_GET_BATTERY_LEVEL;
        bat[9] = 204; // 80%
        assert_eq!(parse_razer_battery_raw(&bat), Some(204));
        assert_eq!(razer_raw_to_percent(204), 80);

        let mut chg = [0u8; RAZER_REPORT_PAYLOAD_LEN];
        chg[0] = STATUS_SUCCESS;
        chg[6] = CMD_CLASS_POWER;
        chg[7] = CMD_GET_CHARGING_STATUS;
        chg[9] = 0x01;
        assert_eq!(parse_razer_charging_state(&chg), ChargingState::Charging);
    }
}
