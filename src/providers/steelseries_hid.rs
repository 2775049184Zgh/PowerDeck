use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::SystemTime;

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidHandle};

const STEELSERIES_VID: u16 = 0x1038;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteelSeriesProtocol {
    /// Arctis 7+ / 7P+ / 7X+ / Nova 7 / Nova 7P / Nova 7X / Nova 5: sends [0x00, 0xB0]
    ArctisPlusOrNova,
    /// Arctis 7 (2017/2019) / Arctis 1 Wireless / Arctis 7P / 7X: sends [0x06, 0x18]
    ArctisLegacy,
    /// Arctis 9: sends [0x00, 0x20]
    Arctis9,
}

#[derive(Debug, Clone, Copy)]
struct SteelSeriesSpec {
    pid: u16,
    name: &'static str,
    protocol: SteelSeriesProtocol,
}

/// Verified SteelSeries wireless gaming headsets (VID 0x1038, HeadsetControl / hid-steelseries PIDs).
const STEELSERIES_SPECS: &[SteelSeriesSpec] = &[
    // Arctis Nova 7 / 7P / 7X / Special Editions
    SteelSeriesSpec { pid: 0x2202, name: "SteelSeries Arctis Nova 7", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x2206, name: "SteelSeries Arctis Nova 7X", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x220A, name: "SteelSeries Arctis Nova 7P", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x223A, name: "SteelSeries Arctis Nova 7 Diablo IV", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x2258, name: "SteelSeries Arctis Nova 7X v2", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x227A, name: "SteelSeries Arctis Nova 7 WoW", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    // Arctis Nova 5 / 5X / 5P
    SteelSeriesSpec { pid: 0x2232, name: "SteelSeries Arctis Nova 5", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x2253, name: "SteelSeries Arctis Nova 5X", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    // Arctis 7+ / 7P+ / 7X+
    SteelSeriesSpec { pid: 0x220E, name: "SteelSeries Arctis 7+", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x2212, name: "SteelSeries Arctis 7X+", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x2216, name: "SteelSeries Arctis 7P+", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    SteelSeriesSpec { pid: 0x2236, name: "SteelSeries Arctis 7+ Destiny 2", protocol: SteelSeriesProtocol::ArctisPlusOrNova },
    // Arctis 7 (2017/2019), Arctis 1 Wireless, Arctis 7P / 7X
    SteelSeriesSpec { pid: 0x1260, name: "SteelSeries Arctis 7", protocol: SteelSeriesProtocol::ArctisLegacy },
    SteelSeriesSpec { pid: 0x12AD, name: "SteelSeries Arctis 7 (2019)", protocol: SteelSeriesProtocol::ArctisLegacy },
    SteelSeriesSpec { pid: 0x12B3, name: "SteelSeries Arctis 1 Wireless", protocol: SteelSeriesProtocol::ArctisLegacy },
    SteelSeriesSpec { pid: 0x12B6, name: "SteelSeries Arctis 1 Wireless Xbox", protocol: SteelSeriesProtocol::ArctisLegacy },
    SteelSeriesSpec { pid: 0x12D5, name: "SteelSeries Arctis 7P", protocol: SteelSeriesProtocol::ArctisLegacy },
    SteelSeriesSpec { pid: 0x12D7, name: "SteelSeries Arctis 7X", protocol: SteelSeriesProtocol::ArctisLegacy },
    // Arctis 9
    SteelSeriesSpec { pid: 0x12C2, name: "SteelSeries Arctis 9", protocol: SteelSeriesProtocol::Arctis9 },
];

/// Native HID battery provider for mainstream SteelSeries wireless gaming headsets (VID 0x1038).
pub struct SteelSeriesHidProvider {
    seen_ids: HashSet<DeviceId>,
}

impl SteelSeriesHidProvider {
    pub fn new() -> Self {
        Self {
            seen_ids: HashSet::new(),
        }
    }
}

impl BatteryProvider for SteelSeriesHidProvider {
    fn name(&self) -> &'static str {
        "SteelSeriesHidProvider"
    }

    fn start(
        &mut self,
        _tx: Sender<ProviderEvent>,
        _shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let grouped = find_steelseries_endpoints();
        let mut present_ids = HashSet::new();
        let now = SystemTime::now();

        for (spec, endpoints) in grouped {
            let dev_id = DeviceId::new(format!("steelseries:{:04x}", spec.pid));
            present_ids.insert(dev_id.clone());

            let mut read_ok = false;
            let mut saw_offline = false;

            for ep in &endpoints {
                match query_steelseries_endpoint(ep, spec.protocol) {
                    SteelSeriesQueryResult::Reading(level, charging) => {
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
                    SteelSeriesQueryResult::HeadsetOffline => {
                        saw_offline = true;
                    }
                    SteelSeriesQueryResult::NotSupported => {}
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

fn find_steelseries_endpoints() -> Vec<(SteelSeriesSpec, Vec<HidDeviceInfo>)> {
    let mut by_pid: HashMap<u16, (SteelSeriesSpec, Vec<HidDeviceInfo>)> = HashMap::new();
    for dev in enumerate_hid_devices() {
        if dev.vid != STEELSERIES_VID || dev.usage_page < 0xFF00 {
            continue;
        }
        if dev.output_report_len < 2 || dev.input_report_len < 4 {
            continue;
        }
        let Some(spec) = STEELSERIES_SPECS.iter().copied().find(|s| s.pid == dev.pid) else {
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
pub enum SteelSeriesQueryResult {
    Reading(u8, ChargingState),
    HeadsetOffline,
    NotSupported,
}

fn query_steelseries_endpoint(
    ep: &HidDeviceInfo,
    protocol: SteelSeriesProtocol,
) -> SteelSeriesQueryResult {
    let Ok(handle) = HidHandle::open_read_write(&ep.path) else {
        return SteelSeriesQueryResult::NotSupported;
    };

    let mut req = vec![0u8; ep.output_report_len.max(64)];
    match protocol {
        SteelSeriesProtocol::ArctisPlusOrNova => {
            req[0] = 0x00;
            req[1] = 0xB0;
        }
        SteelSeriesProtocol::ArctisLegacy => {
            req[0] = 0x06;
            req[1] = 0x18;
        }
        SteelSeriesProtocol::Arctis9 => {
            req[0] = 0x00;
            req[1] = 0x20;
        }
    }

    if handle.write_report(&req, 150).is_err() {
        return SteelSeriesQueryResult::NotSupported;
    }

    let mut buf = vec![0u8; ep.input_report_len.max(64)];
    for _ in 0..3 {
        let Ok(n) = handle.read_report(&mut buf, 180, None) else {
            return SteelSeriesQueryResult::NotSupported;
        };
        let parsed = match protocol {
            SteelSeriesProtocol::ArctisPlusOrNova => parse_arctis_plus_nova_response(&buf[..n]),
            SteelSeriesProtocol::ArctisLegacy => parse_arctis_legacy_response(&buf[..n]),
            SteelSeriesProtocol::Arctis9 => parse_arctis9_response(&buf[..n]),
        };
        if parsed != SteelSeriesQueryResult::NotSupported {
            return parsed;
        }
    }
    SteelSeriesQueryResult::NotSupported
}

/// Parses Arctis 7+ / Nova 7 / Nova 5 status report (`0xB0` header, with or without leading Report ID `0x00`).
/// Layout (after optional Report ID `0x00`):
/// - `[0]`: `0xB0`
/// - `[1]`: connection status (`0x00` = headset off/disconnected, `0x01`/`0x03` = connected)
/// - `[2]`: battery level (`0..=4` discrete steps on Nova 7 / 7+, or `0..=100` percentage on some revisions)
/// - `[3]`: charging state (`0x00` = disconnected, `0x01` = charging, `0x03` = discharging)
///   (on Nova 5 / Gen 2 where `[2]` is charging/flags and `[3]` is percentage `5..=100`, detected automatically)
pub fn parse_arctis_plus_nova_response(raw: &[u8]) -> SteelSeriesQueryResult {
    let data = if raw.first() == Some(&0x00) && raw.get(1) == Some(&0xB0) {
        &raw[1..]
    } else if raw.first() == Some(&0xB0) {
        raw
    } else {
        return SteelSeriesQueryResult::NotSupported;
    };

    if data.len() < 4 {
        return SteelSeriesQueryResult::NotSupported;
    }
    let conn = data[1];
    if conn == 0x00 {
        return SteelSeriesQueryResult::HeadsetOffline;
    }

    let b2 = data[2];
    let b3 = data[3];

    // Standard Nova 7 / Arctis 7+ layout: b2 is 0..=4 discrete steps, b3 is charging status (0/1/3).
    if b2 <= 4 && matches!(b3, 0x00 | 0x01 | 0x03) {
        if b3 == 0x00 && b2 == 0 {
            return SteelSeriesQueryResult::HeadsetOffline;
        }
        let pct = (b2.min(4) * 25).clamp(5, 100);
        let charging = match b3 {
            0x01 => {
                if pct >= 100 {
                    ChargingState::Full
                } else {
                    ChargingState::Charging
                }
            }
            0x03 => ChargingState::Discharging,
            _ => ChargingState::Unknown,
        };
        return SteelSeriesQueryResult::Reading(pct, charging);
    }

    // Percentage firmware variants (b2 in 5..=100, b3 is charging flag 0/1/3).
    if (5..=100).contains(&b2) && matches!(b3, 0x00 | 0x01 | 0x03) {
        let charging = match b3 {
            0x01 => {
                if b2 >= 100 {
                    ChargingState::Full
                } else {
                    ChargingState::Charging
                }
            }
            0x03 => ChargingState::Discharging,
            _ => ChargingState::Discharging,
        };
        return SteelSeriesQueryResult::Reading(b2, charging);
    }

    // Nova 5 / shifted Gen-2 layout: b3 holds 0..=100 percentage, b4 holds charging state.
    if (1..=100).contains(&b3) {
        let chg_byte = data.get(4).copied().unwrap_or(0);
        let charging = if chg_byte == 0x01 {
            if b3 >= 100 {
                ChargingState::Full
            } else {
                ChargingState::Charging
            }
        } else {
            ChargingState::Discharging
        };
        return SteelSeriesQueryResult::Reading(b3, charging);
    }

    SteelSeriesQueryResult::NotSupported
}

/// Parses Arctis 7 (2017/2019) / Arctis 1 Wireless / Arctis 7P / 7X response to `[0x06, 0x18]`.
/// Response: `[0x06, 0x18, battery_pct, ...]` (0..=100; 0 indicates headset off).
pub fn parse_arctis_legacy_response(raw: &[u8]) -> SteelSeriesQueryResult {
    let data = if raw.first() == Some(&0x00) && raw.get(1) == Some(&0x06) {
        &raw[1..]
    } else {
        raw
    };
    if data.len() < 3 || data[0] != 0x06 || data[1] != 0x18 {
        return SteelSeriesQueryResult::NotSupported;
    }
    let pct = data[2];
    if pct == 0 {
        return SteelSeriesQueryResult::HeadsetOffline;
    }
    if pct > 100 {
        return SteelSeriesQueryResult::NotSupported;
    }
    SteelSeriesQueryResult::Reading(pct, ChargingState::Discharging)
}

/// Parses Arctis 9 response to `[0x00, 0x20]`.
/// Layout (after optional leading 0x00): `[0x20, ..., connected_at_1, ..., bat_at_3 (0x64..0x9A), chg_at_4]`.
pub fn parse_arctis9_response(raw: &[u8]) -> SteelSeriesQueryResult {
    let data = if raw.first() == Some(&0x00) && raw.get(1) == Some(&0x20) {
        &raw[1..]
    } else if raw.first() == Some(&0x20) {
        raw
    } else {
        return SteelSeriesQueryResult::NotSupported;
    };
    if data.len() < 5 {
        return SteelSeriesQueryResult::NotSupported;
    }
    if data[1] == 0x00 {
        return SteelSeriesQueryResult::HeadsetOffline;
    }
    // Arctis 9 reports raw battery in 0x64..=0x9A (100..=154) mapped linearly to 0..=100%.
    let raw_bat = data[3];
    if raw_bat < 0x64 {
        return SteelSeriesQueryResult::HeadsetOffline;
    }
    let clamped = raw_bat.clamp(0x64, 0x9A);
    let pct = (((clamped - 0x64) as u32 * 100) / (0x9A - 0x64) as u32).min(100) as u8;
    let charging = if data[4] == 0x01 {
        if pct >= 100 {
            ChargingState::Full
        } else {
            ChargingState::Charging
        }
    } else {
        ChargingState::Discharging
    };
    SteelSeriesQueryResult::Reading(pct, charging)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_nova_7_discrete_and_offline() {
        // Leading 0x00 report ID, 0xB0 header, connected=0x03, level=3 (75%), discharging=0x03
        assert_eq!(
            parse_arctis_plus_nova_response(&[0x00, 0xB0, 0x03, 0x03, 0x03]),
            SteelSeriesQueryResult::Reading(75, ChargingState::Discharging)
        );
        // Charging at 50%
        assert_eq!(
            parse_arctis_plus_nova_response(&[0xB0, 0x01, 0x02, 0x01]),
            SteelSeriesQueryResult::Reading(50, ChargingState::Charging)
        );
        // Offline headset
        assert_eq!(
            parse_arctis_plus_nova_response(&[0xB0, 0x00, 0x00, 0x00]),
            SteelSeriesQueryResult::HeadsetOffline
        );
    }

    #[test]
    fn parse_arctis_legacy_and_arctis9() {
        assert_eq!(
            parse_arctis_legacy_response(&[0x06, 0x18, 68, 0x00]),
            SteelSeriesQueryResult::Reading(68, ChargingState::Discharging)
        );
        assert_eq!(
            parse_arctis_legacy_response(&[0x06, 0x18, 0, 0x00]),
            SteelSeriesQueryResult::HeadsetOffline
        );
        // Arctis 9: 0x7F is midpoint of 0x64..0x9A -> ~50%, charging=1
        assert_eq!(
            parse_arctis9_response(&[0x20, 0x01, 0x00, 0x7F, 0x01]),
            SteelSeriesQueryResult::Reading(50, ChargingState::Charging)
        );
    }
}
