use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidError, HidHandle};
use crate::win32::raii::OwnedHandle;

const RAPOO_VID: u16 = 0x24AE;
const RAPOO_USAGE_PAGE: u16 = 0xFF00;
const RAPOO_USAGE_TELEMETRY: u16 = 0x0002;
const RAPOO_STATUS_REPORT_ID: u8 = 0x07;

struct RapooListener {
    stop_event: Arc<OwnedHandle>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Native read-only Overlapped HID listener for Rapoo 2.4G wireless mice (VID 0x24AE,
/// e.g., VT3 V2 PID 0x1462, VT3 Max, VT7, VT9 series) broadcasting on UsagePage 0xFF00:0x0002.
pub struct RapooHidProvider {
    tx: Option<Sender<ProviderEvent>>,
    shutdown: Arc<AtomicBool>,
    listeners: HashMap<String, RapooListener>,
}

impl RapooHidProvider {
    pub fn new() -> Self {
        Self {
            tx: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            listeners: HashMap::new(),
        }
    }

    fn sync_listeners(&mut self, endpoints: &[HidDeviceInfo]) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let active: HashSet<&str> = endpoints.iter().map(|e| e.path.as_str()).collect();

        let stale: Vec<String> = self
            .listeners
            .keys()
            .filter(|p| !active.contains(p.as_str()))
            .cloned()
            .collect();
        for path in stale {
            if let Some(mut listener) = self.listeners.remove(&path) {
                listener.stop_event.set_event();
                if let Some(t) = listener.thread.take() {
                    let _ = t.join();
                }
            }
        }

        for ep in endpoints {
            if self.listeners.contains_key(&ep.path) {
                continue;
            }
            let Ok(stop_event) = OwnedHandle::create_manual_event(false) else {
                continue;
            };
            let stop_arc = Arc::new(stop_event);
            let stop_for_thread = Arc::clone(&stop_arc);
            let shutdown = Arc::clone(&self.shutdown);
            let tx_clone = tx.clone();
            let ep_clone = ep.clone();

            if let Ok(handle) = thread::Builder::new()
                .name("powerdeck-rapoo-io".into())
                .spawn(move || {
                    run_rapoo_listener(ep_clone, tx_clone, shutdown, stop_for_thread);
                })
            {
                self.listeners.insert(
                    ep.path.clone(),
                    RapooListener {
                        stop_event: stop_arc,
                        thread: Some(handle),
                    },
                );
            }
        }
    }
}

impl BatteryProvider for RapooHidProvider {
    fn name(&self) -> &'static str {
        "RapooHidProvider"
    }

    fn start(
        &mut self,
        tx: Sender<ProviderEvent>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        self.tx = Some(tx);
        self.shutdown = shutdown;
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let endpoints = find_rapoo_telemetry_endpoints();
        self.sync_listeners(&endpoints);

        // Also attempt a passive non-intrusive Feature Report read on poll if supported.
        for ep in &endpoints {
            if ep.feature_report_len >= 9 {
                if let Ok(handle) = HidHandle::open_read_only(&ep.path) {
                    let mut fbuf = vec![0u8; ep.feature_report_len];
                    fbuf[0] = RAPOO_STATUS_REPORT_ID;
                    if handle.get_feature(&mut fbuf).is_ok() {
                        if let Some((level, charging)) = parse_rapoo_status_report(&fbuf) {
                            let _ = tx.send(ProviderEvent::Reading(build_reading(ep, level, charging)));
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        for (_, mut listener) in self.listeners.drain() {
            listener.stop_event.set_event();
            if let Some(t) = listener.thread.take() {
                let _ = t.join();
            }
        }
    }
}

fn find_rapoo_telemetry_endpoints() -> Vec<HidDeviceInfo> {
    let all: Vec<HidDeviceInfo> = enumerate_hid_devices()
        .into_iter()
        .filter(|d| {
            d.vid == RAPOO_VID
                && d.usage_page == RAPOO_USAGE_PAGE
                && d.input_report_len >= 9
        })
        .collect();

    // Prefer Usage 0x0002 (known telemetry collection); if none match, listen to all FF00 collections >= 9 bytes.
    let exact: Vec<HidDeviceInfo> = all
        .iter()
        .filter(|d| d.usage == RAPOO_USAGE_TELEMETRY)
        .cloned()
        .collect();
    if !exact.is_empty() {
        exact
    } else {
        all
    }
}

fn rapoo_device_id(ep: &HidDeviceInfo) -> DeviceId {
    DeviceId::new(format!("rapoo:{:04x}", ep.pid))
}

fn rapoo_device_name(ep: &HidDeviceInfo) -> String {
    match ep.pid {
        0x1462 => "Rapoo VT3 V2".to_string(),
        _ => {
            let raw = ep.display_name();
            if raw.to_lowercase().contains("rapoo") {
                raw
            } else {
                format!("Rapoo Mouse ({:04X})", ep.pid)
            }
        }
    }
}

fn build_reading(ep: &HidDeviceInfo, level: u8, charging: ChargingState) -> DeviceReading {
    let name = rapoo_device_name(ep);
    let lower = name.to_lowercase();
    let category = if lower.contains("keyboard") || lower.contains("键盘") || lower.contains("ralemo") {
        DeviceCategory::Keyboard
    } else {
        DeviceCategory::Mouse
    };
    DeviceReading {
        id: rapoo_device_id(ep),
        name,
        level: Some(level),
        charging,
        is_connected: true,
        is_sleeping: false,
        protocol: DeviceProtocol::Hid24G,
        category: Some(category),
        timestamp: SystemTime::now(),
    }
}

/// Parses Rapoo 2.4G vendor HID status input report (Report ID 0x07, typically 19 bytes).
/// - Byte 0: Report ID (0x07)
/// - Byte 7: Battery state (0 = invalid/sleeping, 1 = discharging, 2 = charging)
/// - Byte 8: Battery percentage (0..=100)
pub fn parse_rapoo_status_report(report: &[u8]) -> Option<(u8, ChargingState)> {
    if report.len() < 9 || report[0] != RAPOO_STATUS_REPORT_ID {
        return None;
    }
    let state_byte = report[7];
    let pct = report[8];
    if pct > 100 {
        return None;
    }
    let charging = match state_byte {
        1 => ChargingState::Discharging,
        2 => {
            if pct >= 100 {
                ChargingState::Full
            } else {
                ChargingState::Charging
            }
        }
        _ => return None, // 0 = invalid/sleeping -> preserve last known level
    };
    Some((pct, charging))
}

fn run_rapoo_listener(
    ep: HidDeviceInfo,
    tx: Sender<ProviderEvent>,
    shutdown: Arc<AtomicBool>,
    stop_event: Arc<OwnedHandle>,
) {
    let Ok(handle) = HidHandle::open_read_only(&ep.path) else {
        crate::log_warn!("RapooHidProvider: failed to open {}", ep.path);
        return;
    };
    crate::log_info!(
        "RapooHidProvider listening on {:04X}:{:04X} UP=0x{:04X} U=0x{:04X} in_len={}",
        ep.vid,
        ep.pid,
        ep.usage_page,
        ep.usage,
        ep.input_report_len
    );

    let mut buf = vec![0u8; ep.input_report_len.max(64)];
    let mut ever_seen = false;
    let mut idle_timeouts = 0u32;

    while !shutdown.load(Ordering::Relaxed) {
        match handle.read_report(&mut buf, 5000, Some(stop_event.raw())) {
            Ok(n) if n >= 9 => {
                idle_timeouts = 0;
                if let Some((level, charging)) = parse_rapoo_status_report(&buf[..n]) {
                    ever_seen = true;
                    let _ = tx.send(ProviderEvent::Reading(build_reading(&ep, level, charging)));
                } else if buf[0] == RAPOO_STATUS_REPORT_ID && buf[7] == 0 && ever_seen {
                    let _ = tx.send(ProviderEvent::MarkSleeping {
                        id: rapoo_device_id(&ep),
                    });
                }
            }
            Err(HidError::Timeout) => {
                idle_timeouts += 1;
                // After ~60s of no telemetry packets, mark sleeping while preserving LastKnownLevel.
                if ever_seen && idle_timeouts == 12 {
                    let _ = tx.send(ProviderEvent::MarkSleeping {
                        id: rapoo_device_id(&ep),
                    });
                }
            }
            Err(HidError::Cancelled) => break,
            Err(_) => {
                thread::sleep(Duration::from_millis(500));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rapoo_vt3_v2_discharging_and_charging_packets() {
        let discharging = [
            0x07, 0x20, 0x03, 0x20, 0x03, 0x20, 0x03, 0x01, 0x19, 0x00, 0x04, 0x84, 0x00, 0x17,
            0x46, 0x00, 0x02, 0x03, 0xBC,
        ];
        assert_eq!(
            parse_rapoo_status_report(&discharging),
            Some((25, ChargingState::Discharging))
        );

        let charging = [
            0x07, 0x22, 0x03, 0x20, 0x03, 0x20, 0x03, 0x02, 0x55, 0x00, 0x04, 0x84, 0x00, 0x17,
            0x46, 0x00, 0x02, 0x03, 0x00,
        ];
        assert_eq!(
            parse_rapoo_status_report(&charging),
            Some((85, ChargingState::Charging))
        );

        // State byte 0 = invalid/sleeping -> returns None so manager preserves LastKnownLevel
        let sleeping = [0x07, 0x20, 0, 0, 0, 0, 0, 0x00, 0x00];
        assert_eq!(parse_rapoo_status_report(&sleeping), None);
    }
}
