use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidError, HidHandle};
use crate::win32::raii::OwnedHandle;

const LOGITECH_VID: u16 = 0x046D;
const HIDPP_SHORT_REPORT_ID: u8 = 0x10;
const HIDPP_LONG_REPORT_ID: u8 = 0x11;
const HIDPP_SHORT_LEN: usize = 7;
const HIDPP_LONG_LEN: usize = 20;
const SW_ID: u8 = 0x0A;

const FEAT_ROOT: u16 = 0x0000;
const FEAT_DEVICE_NAME: u16 = 0x0005;
const FEAT_BATTERY_STATUS: u16 = 0x1000;
const FEAT_BATTERY_VOLTAGE: u16 = 0x1001;
const FEAT_UNIFIED_BATTERY: u16 = 0x1004;
const FEAT_ADC_MEASUREMENT: u16 = 0x1F20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryFeatureKind {
    UnifiedBattery, // 0x1004
    BatteryStatus,  // 0x1000
    BatteryVoltage, // 0x1001
    AdcMeasurement, // 0x1F20
}

#[derive(Debug, Clone)]
struct DiscoveredSlot {
    device_id: DeviceId,
    name: String,
    category: Option<DeviceCategory>,
    slot: u8,
    feature_index: u8,
    feature_kind: BatteryFeatureKind,
}

struct ReceiverListener {
    stop_event: Arc<OwnedHandle>,
    thread: Option<thread::JoinHandle<()>>,
}

pub struct LogitechHidProvider {
    tx: Option<Sender<ProviderEvent>>,
    shutdown: Arc<AtomicBool>,
    /// Maps HID device path -> discovered sub-devices on that receiver/dongle.
    slots_by_path: Arc<Mutex<HashMap<String, Vec<DiscoveredSlot>>>>,
    seen_pids: HashSet<u16>,
    seen_ids_by_pid: HashMap<u16, HashSet<DeviceId>>,
    listeners: HashMap<String, ReceiverListener>,
}

impl LogitechHidProvider {
    pub fn new() -> Self {
        Self {
            tx: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            slots_by_path: Arc::new(Mutex::new(HashMap::new())),
            seen_pids: HashSet::new(),
            seen_ids_by_pid: HashMap::new(),
            listeners: HashMap::new(),
        }
    }

    fn ensure_listeners(&mut self, endpoints: &[HidDeviceInfo]) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let active_paths: HashSet<&str> = endpoints.iter().map(|e| e.path.as_str()).collect();

        // Stop listeners for removed receivers.
        let removed: Vec<String> = self
            .listeners
            .keys()
            .filter(|p| !active_paths.contains(p.as_str()))
            .cloned()
            .collect();
        for path in removed {
            if let Some(mut listener) = self.listeners.remove(&path) {
                listener.stop_event.set_event();
                if let Some(t) = listener.thread.take() {
                    let _ = t.join();
                }
            }
        }

        // Start Overlapped I/O broadcast listener for each new receiver endpoint.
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
            let slots_map = Arc::clone(&self.slots_by_path);
            let tx_clone = tx.clone();
            let ep_clone = ep.clone();

            if let Ok(handle) = thread::Builder::new()
                .name("powerdeck-logi-io".into())
                .spawn(move || {
                    run_logitech_event_listener(ep_clone, slots_map, tx_clone, shutdown, stop_for_thread);
                })
            {
                self.listeners.insert(
                    ep.path.clone(),
                    ReceiverListener {
                        stop_event: stop_arc,
                        thread: Some(handle),
                    },
                );
            }
        }
    }
}

impl BatteryProvider for LogitechHidProvider {
    fn name(&self) -> &'static str {
        "LogitechHidProvider"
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
        let endpoints = find_logitech_hidpp_endpoints();
        self.ensure_listeners(&endpoints);

        let active_pids: HashSet<u16> = endpoints.iter().map(|e| e.pid).collect();
        let removed_pids: Vec<u16> = self
            .seen_pids
            .iter()
            .filter(|pid| !active_pids.contains(pid))
            .copied()
            .collect();
        for pid in removed_pids {
            if let Some(ids) = self.seen_ids_by_pid.get(&pid) {
                for id in ids {
                    let _ = tx.send(ProviderEvent::MarkDisconnected { id: id.clone() });
                }
            }
        }

        for ep in &endpoints {
            self.seen_pids.insert(ep.pid);
            let Ok(handle) = HidHandle::open_read_write(&ep.path) else {
                continue;
            };
            let use_long = ep.output_report_len >= HIDPP_LONG_LEN
                && ep.input_report_len >= HIDPP_LONG_LEN;
            let report_len = if use_long {
                ep.output_report_len.max(HIDPP_LONG_LEN)
            } else {
                ep.output_report_len.max(HIDPP_SHORT_LEN)
            };

            let mut discovered = Vec::new();
            // Probe sub-devices 0x01..=0x06 (Unifying/Bolt/Lightspeed receiver) and 0xFF (direct dongle).
            for slot in [0x01u8, 0x02, 0x03, 0x04, 0x05, 0x06, 0xFF] {
                match probe_and_read_slot(&handle, ep, slot, use_long, report_len) {
                    SlotPollResult::Reading(slot_info, reading) => {
                        self.seen_ids_by_pid
                            .entry(ep.pid)
                            .or_default()
                            .insert(reading.id.clone());
                        let _ = tx.send(ProviderEvent::Reading(reading));
                        if let Some(info) = slot_info {
                            discovered.push(info);
                        }
                    }
                    SlotPollResult::Sleeping(dev_id) => {
                        // Preserve LastKnownLevel on sleeping devices.
                        let _ = tx.send(ProviderEvent::MarkSleeping { id: dev_id });
                    }
                    SlotPollResult::NotPresent => {}
                }
            }

            if !discovered.is_empty() {
                if let Ok(mut map) = self.slots_by_path.lock() {
                    map.insert(ep.path.clone(), discovered);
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

fn find_logitech_hidpp_endpoints() -> Vec<HidDeviceInfo> {
    let mut all: Vec<HidDeviceInfo> = enumerate_hid_devices()
        .into_iter()
        .filter(|d| {
            d.vid == LOGITECH_VID
                && (d.usage_page == 0xFF00 || d.usage_page == 0xFF43)
                && (d.output_report_len >= HIDPP_SHORT_LEN)
                && (d.input_report_len >= HIDPP_SHORT_LEN)
        })
        .collect();

    // Prefer long-report endpoints when the same PID exposes both 0xFF00 short and long collections.
    all.sort_by(|a, b| b.output_report_len.cmp(&a.output_report_len));

    let mut seen_key = HashSet::new();
    let mut deduped = Vec::new();
    for dev in all {
        // Keep distinct usage_page / report length combinations per PID, preferring long (20B) first.
        let key = (dev.pid, dev.usage_page, dev.output_report_len >= HIDPP_LONG_LEN);
        if seen_key.insert(key) {
            deduped.push(dev);
        }
    }
    deduped
}

enum SlotPollResult {
    Reading(Option<DiscoveredSlot>, DeviceReading),
    Sleeping(DeviceId),
    NotPresent,
}

fn probe_and_read_slot(
    handle: &HidHandle,
    ep: &HidDeviceInfo,
    slot: u8,
    use_long: bool,
    report_len: usize,
) -> SlotPollResult {
    let dev_id = DeviceId::new(format!("logi:{:04x}:{:02x}", ep.pid, slot));

    // Step 1: Root Ping (feature 0x00, function 0x01) to verify HID++ 2.0 responsiveness.
    let ping_resp = match hidpp_request(handle, slot, 0x00, 0x01, &[0x00, 0x00, 0xAA], use_long, report_len) {
        Ok(resp) => resp,
        Err(HidppError::DeviceOffline) => return SlotPollResult::Sleeping(dev_id),
        Err(HidppError::Hidpp10Fallback) => {
            return probe_hidpp10_slot(handle, ep, slot, dev_id, report_len);
        }
        Err(HidppError::Timeout | HidppError::Io) => return SlotPollResult::NotPresent,
    };

    // If protocol major < 2, fall back to HID++ 1.0 battery registers (legacy Unifying devices).
    if ping_resp.len() < 7 || ping_resp[4] < 2 {
        return probe_hidpp10_slot(handle, ep, slot, dev_id, report_len);
    }

    // Step 2: Query battery feature index by priority: 0x1004 > 0x1000 > 0x1001 > 0x1F20.
    let priority = [
        (FEAT_UNIFIED_BATTERY, BatteryFeatureKind::UnifiedBattery),
        (FEAT_BATTERY_STATUS, BatteryFeatureKind::BatteryStatus),
        (FEAT_BATTERY_VOLTAGE, BatteryFeatureKind::BatteryVoltage),
        (FEAT_ADC_MEASUREMENT, BatteryFeatureKind::AdcMeasurement),
    ];

    let mut chosen: Option<(u8, BatteryFeatureKind)> = None;
    for (feat_id, kind) in priority {
        if let Some(idx) = query_feature_index(handle, slot, feat_id, use_long, report_len) {
            chosen = Some((idx, kind));
            break;
        }
    }

    let Some((feat_idx, feat_kind)) = chosen else {
        return SlotPollResult::NotPresent;
    };

    // Step 3: Read human-friendly device name & hardware device type via feature 0x0005.
    let (queried_name, hw_category) = query_device_name_and_type(handle, slot, use_long, report_len);
    let name = queried_name.unwrap_or_else(|| ep.display_name());

    // Step 4: Query battery status from the selected feature.
    let query_fn = match feat_kind {
        BatteryFeatureKind::UnifiedBattery => 0x01, // GetStatus
        BatteryFeatureKind::BatteryStatus => 0x00,  // GetBatteryLevelStatus
        BatteryFeatureKind::BatteryVoltage => 0x00, // GetBatteryVoltage
        BatteryFeatureKind::AdcMeasurement => 0x00, // GetAdcMeasurement
    };

    match hidpp_request(handle, slot, feat_idx, query_fn, &[], use_long, report_len) {
        Ok(resp) => {
            if let Some((level, charging)) = parse_battery_payload(feat_kind, &resp[4..]) {
                let slot_info = DiscoveredSlot {
                    device_id: dev_id.clone(),
                    name: name.clone(),
                    category: hw_category,
                    slot,
                    feature_index: feat_idx,
                    feature_kind: feat_kind,
                };
                let reading = DeviceReading {
                    id: dev_id,
                    name,
                    level: Some(level),
                    charging,
                    is_connected: true,
                    is_sleeping: false,
                    protocol: DeviceProtocol::Hid24G,
                    category: hw_category,
                    timestamp: SystemTime::now(),
                };
                SlotPollResult::Reading(Some(slot_info), reading)
            } else {
                SlotPollResult::NotPresent
            }
        }
        Err(HidppError::DeviceOffline | HidppError::Timeout) => SlotPollResult::Sleeping(dev_id),
        Err(HidppError::Io | HidppError::Hidpp10Fallback) => SlotPollResult::NotPresent,
    }
}

/// Probes legacy Logitech HID++ 1.0 devices (e.g. M705, M510, Performance MX, K270, K400, K520, K800)
/// via register 0x0D (Battery Mileage) with fallback to register 0x07 (Battery Status).
fn probe_hidpp10_slot(
    handle: &HidHandle,
    ep: &HidDeviceInfo,
    slot: u8,
    dev_id: DeviceId,
    report_len: usize,
) -> SlotPollResult {
    // Only probe receiver slots 0x01..=0x06 or direct 0xFF using short HID++ 1.0 packets.
    let reg_0d = hidpp10_read_register(handle, slot, 0x0D, report_len);
    if let Ok(resp) = reg_0d {
        if let Some((level, charging)) = parse_hidpp10_battery_mileage(&resp[4..]) {
            let name = format!("{} (#{slot})", ep.display_name());
            return SlotPollResult::Reading(
                None,
                DeviceReading {
                    id: dev_id,
                    name,
                    level: Some(level),
                    charging,
                    is_connected: true,
                    is_sleeping: false,
                    protocol: DeviceProtocol::Hid24G,
                    category: None,
                    timestamp: SystemTime::now(),
                },
            );
        }
    } else if matches!(reg_0d, Err(HidppError::DeviceOffline)) {
        return SlotPollResult::Sleeping(dev_id);
    }

    match hidpp10_read_register(handle, slot, 0x07, report_len) {
        Ok(resp) => {
            if let Some((level, charging)) = parse_hidpp10_battery_status(&resp[4..]) {
                let name = format!("{} (#{slot})", ep.display_name());
                return SlotPollResult::Reading(
                    None,
                    DeviceReading {
                        id: dev_id,
                        name,
                        level: Some(level),
                        charging,
                        is_connected: true,
                        is_sleeping: false,
                        protocol: DeviceProtocol::Hid24G,
                        category: None,
                        timestamp: SystemTime::now(),
                    },
                );
            }
            SlotPollResult::NotPresent
        }
        Err(HidppError::DeviceOffline) => SlotPollResult::Sleeping(dev_id),
        Err(_) => SlotPollResult::NotPresent,
    }
}

fn hidpp10_read_register(
    handle: &HidHandle,
    device_index: u8,
    register: u8,
    report_len: usize,
) -> Result<Vec<u8>, HidppError> {
    let len = report_len.max(HIDPP_SHORT_LEN);
    let mut req = vec![0u8; len];
    req[0] = HIDPP_SHORT_REPORT_ID;
    req[1] = device_index;
    req[2] = 0x81; // GET_REGISTER
    req[3] = register;

    handle.write_report(&req, 150).map_err(|_| HidppError::Io)?;

    let mut buf = vec![0u8; len.max(HIDPP_LONG_LEN)];
    for _ in 0..4 {
        let n = match handle.read_report(&mut buf, 160, None) {
            Ok(n) => n,
            Err(HidError::Timeout) => return Err(HidppError::Timeout),
            Err(_) => return Err(HidppError::Io),
        };
        if n < 7 || buf[0] != HIDPP_SHORT_REPORT_ID || buf[1] != device_index {
            continue;
        }
        if is_hidpp_offline_error(&buf[..n]) {
            return Err(HidppError::DeviceOffline);
        }
        if buf[2] == 0x8F {
            return Err(HidppError::Timeout);
        }
        if buf[2] == 0x81 && buf[3] == register {
            return Ok(buf[..n].to_vec());
        }
    }
    Err(HidppError::Timeout)
}

/// Parses HID++ 1.0 Register 0x0D (Battery Mileage):
/// params[0] = charge percentage (1..=100), params[2] bits 6..7 = charging status.
pub fn parse_hidpp10_battery_mileage(params: &[u8]) -> Option<(u8, ChargingState)> {
    if params.len() < 3 {
        return None;
    }
    let pct = params[0];
    if pct == 0 || pct > 100 {
        return None;
    }
    let charging = match (params[2] >> 6) & 0x03 {
        0 => ChargingState::Discharging,
        1 => ChargingState::Charging,
        2 => ChargingState::Full,
        _ => ChargingState::Unknown,
    };
    Some((pct, charging))
}

/// Parses HID++ 1.0 Register 0x07 (Battery Status):
/// params[0] = discrete level (1=Critical 5%, 3=Low 20%, 5=Good 50%, 7=Full 90%),
/// params[1] = charging state (0x21/0x22/0x25=Charging, 0x26=Full, 0x00=Discharging).
pub fn parse_hidpp10_battery_status(params: &[u8]) -> Option<(u8, ChargingState)> {
    if params.len() < 2 {
        return None;
    }
    let level = match params[0] {
        1 => 5,
        3 => 20,
        5 => 50,
        7 => 90,
        9 => 100,
        _ => return None,
    };
    let charging = match params[1] {
        0x00 => ChargingState::Discharging,
        0x21 | 0x22 | 0x25 => ChargingState::Charging,
        0x26 => ChargingState::Full,
        _ => ChargingState::Unknown,
    };
    Some((level, charging))
}

fn query_feature_index(
    handle: &HidHandle,
    slot: u8,
    feature_id: u16,
    use_long: bool,
    report_len: usize,
) -> Option<u8> {
    let hi = (feature_id >> 8) as u8;
    let lo = (feature_id & 0xFF) as u8;
    let resp = hidpp_request(handle, slot, FEAT_ROOT as u8, 0x00, &[hi, lo], use_long, report_len).ok()?;
    let idx = *resp.get(4)?;
    if idx == 0 {
        None
    } else {
        Some(idx)
    }
}

fn query_device_name_and_type(
    handle: &HidHandle,
    slot: u8,
    use_long: bool,
    report_len: usize,
) -> (Option<String>, Option<DeviceCategory>) {
    let Some(name_feat) = query_feature_index(handle, slot, FEAT_DEVICE_NAME, use_long, report_len)
    else {
        return (None, None);
    };

    // Function 0x02: getDeviceType -> byte 4: 0=Keyboard, 2=Numpad, 3=Mouse, 4=Touchpad, 5=Trackball, 8=Headset
    let hw_category = hidpp_request(handle, slot, name_feat, 0x02, &[], use_long, report_len)
        .ok()
        .and_then(|resp| resp.get(4).copied())
        .and_then(hidpp_device_type_to_category);

    let name = (|| {
        let count_resp =
            hidpp_request(handle, slot, name_feat, 0x00, &[], use_long, report_len).ok()?;
        let total_len = (*count_resp.get(4)? as usize).min(64);
        if total_len == 0 {
            return None;
        }

        let mut bytes = Vec::with_capacity(total_len);
        while bytes.len() < total_len {
            let offset = bytes.len() as u8;
            let chunk_resp =
                hidpp_request(handle, slot, name_feat, 0x01, &[offset], use_long, report_len)
                    .ok()?;
            let payload = chunk_resp.get(4..)?;
            let take = (total_len - bytes.len()).min(payload.len());
            bytes.extend_from_slice(&payload[..take]);
            if take == 0 {
                break;
            }
        }

        let s = String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    })();

    (name, hw_category)
}

pub fn hidpp_device_type_to_category(dev_type: u8) -> Option<DeviceCategory> {
    match dev_type {
        0 | 2 => Some(DeviceCategory::Keyboard),
        3 | 4 | 5 => Some(DeviceCategory::Mouse),
        8 => Some(DeviceCategory::Headset),
        _ => None,
    }
}

#[derive(Debug)]
enum HidppError {
    DeviceOffline,
    Hidpp10Fallback,
    Timeout,
    Io,
}

fn hidpp_request(
    handle: &HidHandle,
    device_index: u8,
    feature_index: u8,
    function_id: u8,
    params: &[u8],
    use_long: bool,
    report_len: usize,
) -> Result<Vec<u8>, HidppError> {
    let len = if use_long {
        report_len.max(HIDPP_LONG_LEN)
    } else {
        report_len.max(HIDPP_SHORT_LEN)
    };
    let mut req = vec![0u8; len];
    req[0] = if use_long {
        HIDPP_LONG_REPORT_ID
    } else {
        HIDPP_SHORT_REPORT_ID
    };
    req[1] = device_index;
    req[2] = feature_index;
    req[3] = ((function_id & 0x0F) << 4) | (SW_ID & 0x0F);
    for (i, &b) in params.iter().enumerate() {
        if 4 + i < req.len() {
            req[4 + i] = b;
        }
    }

    handle.write_report(&req, 150).map_err(|_| HidppError::Io)?;

    // Read up to 6 incoming packets within ~220ms to find matching response.
    let mut buf = vec![0u8; len.max(HIDPP_LONG_LEN)];
    for _ in 0..6 {
        let n = match handle.read_report(&mut buf, 180, None) {
            Ok(n) => n,
            Err(HidError::Timeout) => return Err(HidppError::Timeout),
            Err(_) => return Err(HidppError::Io),
        };
        if n < 7 {
            continue;
        }
        if buf[0] != HIDPP_SHORT_REPORT_ID && buf[0] != HIDPP_LONG_REPORT_ID {
            continue;
        }
        if buf[1] != device_index {
            continue;
        }
        // Check HID++ 1.0 (0x8F) or HID++ 2.0 (0xFF) error frame.
        if is_hidpp_offline_error(&buf[..n]) {
            return Err(HidppError::DeviceOffline);
        }
        // HID++ 1.0 ERR_INVALID_SUBID (0x01) on Root Ping indicates a legacy HID++ 1.0 device.
        if feature_index == 0x00 && buf[2] == 0x8F && buf[5] == 0x01 {
            return Err(HidppError::Hidpp10Fallback);
        }
        if buf[2] == feature_index && (buf[3] & 0x0F) == SW_ID {
            return Ok(buf[..n].to_vec());
        }
    }
    Err(HidppError::Timeout)
}

/// Detects HID++ error frames indicating a sleeping/unreachable sub-device.
pub fn is_hidpp_offline_error(frame: &[u8]) -> bool {
    if frame.len() < 6 {
        return false;
    }
    // HID++ 1.0 error (0x8F): byte 5 = 0x08 (ResourceError) or 0x09 (UnknownDevice)
    if frame[2] == 0x8F && matches!(frame[5], 0x08 | 0x09) {
        return true;
    }
    // HID++ 2.0 error (0xFF): byte 5 = error code (0x08 ResourceError, 0x09 UnknownDevice)
    if frame[2] == 0xFF && matches!(frame[5], 0x08 | 0x09) {
        return true;
    }
    false
}

/// Parses HID++ 2.0 battery feature payloads (bytes starting at offset 4 of report).
pub fn parse_battery_payload(kind: BatteryFeatureKind, params: &[u8]) -> Option<(u8, ChargingState)> {
    match kind {
        BatteryFeatureKind::UnifiedBattery => {
            // [0] = state_of_charge (0..100), [1] = level_flags, [2] = charging_status
            let pct = *params.first()?;
            let status_byte = *params.get(2).unwrap_or(&0);
            let charging = match status_byte {
                0 => ChargingState::Discharging,
                1 | 2 => ChargingState::Charging, // Recharging / Almost full
                3 => ChargingState::Full,
                4 => ChargingState::Charging,     // Slow recharge
                _ => ChargingState::Unknown,
            };
            let level = if pct <= 100 && pct > 0 {
                pct
            } else {
                // Fallback to coarse level flags if exact percentage is 0 while bitmask is present.
                let flags = *params.get(1).unwrap_or(&0);
                if flags & 0x08 != 0 {
                    100
                } else if flags & 0x04 != 0 {
                    50
                } else if flags & 0x02 != 0 {
                    20
                } else if flags & 0x01 != 0 {
                    5
                } else {
                    pct.min(100)
                }
            };
            Some((level.min(100), charging))
        }
        BatteryFeatureKind::BatteryStatus => {
            // [0] = level (0..100), [1] = next_level, [2] = status
            let pct = *params.first()?;
            let status_byte = *params.get(2).unwrap_or(&0);
            let charging = match status_byte {
                0 => ChargingState::Discharging,
                1 | 2 | 4 => ChargingState::Charging,
                3 => ChargingState::Full,
                _ => ChargingState::Unknown,
            };
            Some((pct.min(100), charging))
        }
        BatteryFeatureKind::BatteryVoltage => {
            // [0..2] = big-endian voltage in mV, [2] = flags (bit 7 = external power / charging)
            if params.len() < 2 {
                return None;
            }
            let mv = u16::from_be_bytes([params[0], params[1]]);
            if mv < 2500 || mv > 5000 {
                return None;
            }
            let flags = *params.get(2).unwrap_or(&0);
            let charging = if (flags & 0x80) != 0 {
                if (flags & 0x07) == 0x03 {
                    ChargingState::Full
                } else {
                    ChargingState::Charging
                }
            } else {
                ChargingState::Discharging
            };
            Some((liion_mv_to_percent(mv), charging))
        }
        BatteryFeatureKind::AdcMeasurement => {
            // [0..2] = big-endian ADC voltage in mV, [2] = flags (bit 0 = valid, bit 1 = charging)
            if params.len() < 3 {
                return None;
            }
            let mv = u16::from_be_bytes([params[0], params[1]]);
            if mv < 2500 || mv > 5000 {
                return None;
            }
            let flags = params[2];
            let charging = if (flags & 0x02) != 0 {
                ChargingState::Charging
            } else {
                ChargingState::Discharging
            };
            Some((liion_mv_to_percent(mv), charging))
        }
    }
}

/// Piecewise linear discharge curve mapping single-cell Li-Ion voltage (mV) to 0..=100%.
pub fn liion_mv_to_percent(mv: u16) -> u8 {
    const CURVE: &[(u16, u8)] = &[
        (3400, 0),
        (3680, 20),
        (3850, 50),
        (4060, 85),
        (4200, 100),
    ];

    if mv <= CURVE[0].0 {
        return 0;
    }
    if mv >= CURVE[CURVE.len() - 1].0 {
        return 100;
    }
    for win in CURVE.windows(2) {
        let (v0, p0) = win[0];
        let (v1, p1) = win[1];
        if mv >= v0 && mv <= v1 {
            let num = (mv - v0) as u32 * (p1 - p0) as u32;
            let den = (v1 - v0) as u32;
            return (p0 as u32 + (num + den / 2) / den).min(100) as u8;
        }
    }
    100
}

/// Event-driven Overlapped I/O listener capturing unsolicited HID++ 2.0 battery broadcasts
/// (e.g., plugging in USB-C charging cable or waking mouse from sleep).
fn run_logitech_event_listener(
    ep: HidDeviceInfo,
    slots_map: Arc<Mutex<HashMap<String, Vec<DiscoveredSlot>>>>,
    tx: Sender<ProviderEvent>,
    shutdown: Arc<AtomicBool>,
    stop_event: Arc<OwnedHandle>,
) {
    let Ok(handle) = HidHandle::open_read_only(&ep.path) else {
        return;
    };
    let mut buf = vec![0u8; ep.input_report_len.max(HIDPP_LONG_LEN)];

    while !shutdown.load(Ordering::Relaxed) {
        match handle.read_report(&mut buf, 5000, Some(stop_event.raw())) {
            Ok(n) if n >= 7 => {
                if buf[0] != HIDPP_SHORT_REPORT_ID && buf[0] != HIDPP_LONG_REPORT_ID {
                    continue;
                }
                // Unsolicited notifications have sw_id == 0 (low nibble of byte 3).
                if (buf[3] & 0x0F) != 0 {
                    continue;
                }
                let slot = buf[1];
                let feat_idx = buf[2];

                let matched = slots_map.lock().ok().and_then(|map| {
                    map.get(&ep.path)?
                        .iter()
                        .find(|s| s.slot == slot && s.feature_index == feat_idx)
                        .cloned()
                });

                if let Some(info) = matched {
                    if let Some((level, charging)) =
                        parse_battery_payload(info.feature_kind, &buf[4..n])
                    {
                        let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                            id: info.device_id,
                            name: info.name,
                            level: Some(level),
                            charging,
                            is_connected: true,
                            is_sleeping: false,
                            protocol: DeviceProtocol::Hid24G,
                            category: info.category,
                            timestamp: SystemTime::now(),
                        }));
                    }
                }
            }
            Err(HidError::Timeout) => continue,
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
    fn liion_voltage_curve_matches_anchor_points() {
        assert_eq!(liion_mv_to_percent(3300), 0);
        assert_eq!(liion_mv_to_percent(3400), 0);
        assert_eq!(liion_mv_to_percent(3680), 20);
        assert_eq!(liion_mv_to_percent(3850), 50);
        assert_eq!(liion_mv_to_percent(4060), 85);
        assert_eq!(liion_mv_to_percent(4200), 100);
        assert_eq!(liion_mv_to_percent(4250), 100);
        // Midpoint between 3850 (50%) and 4060 (85%) -> ~68%
        let mid = liion_mv_to_percent(3955);
        assert!((67..=68).contains(&mid));
    }

    #[test]
    fn parse_unified_battery_1004() {
        let (lvl, chg) =
            parse_battery_payload(BatteryFeatureKind::UnifiedBattery, &[82, 0x04, 0x01]).unwrap();
        assert_eq!(lvl, 82);
        assert_eq!(chg, ChargingState::Charging);

        let (lvl2, chg2) =
            parse_battery_payload(BatteryFeatureKind::UnifiedBattery, &[100, 0x08, 0x03]).unwrap();
        assert_eq!(lvl2, 100);
        assert_eq!(chg2, ChargingState::Full);
    }

    #[test]
    fn parse_battery_voltage_1001() {
        // 3850 mV = 0x0F0A, discharging (flags = 0x00)
        let (lvl, chg) =
            parse_battery_payload(BatteryFeatureKind::BatteryVoltage, &[0x0F, 0x0A, 0x00]).unwrap();
        assert_eq!(lvl, 50);
        assert_eq!(chg, ChargingState::Discharging);
    }

    #[test]
    fn detect_hidpp_offline_error_frames() {
        assert!(is_hidpp_offline_error(&[0x10, 0x01, 0x8F, 0x00, 0x00, 0x08, 0x00]));
        assert!(is_hidpp_offline_error(&[0x11, 0x02, 0xFF, 0x01, 0x00, 0x09, 0x00]));
        assert!(!is_hidpp_offline_error(&[0x11, 0x01, 0x05, 0x0A, 0x55, 0x00, 0x00]));
    }

    #[test]
    fn parse_hidpp10_legacy_unifying_registers() {
        assert_eq!(
            parse_hidpp10_battery_mileage(&[75, 0x00, 0x00]),
            Some((75, ChargingState::Discharging))
        );
        assert_eq!(
            parse_hidpp10_battery_mileage(&[88, 0x00, 0x40]),
            Some((88, ChargingState::Charging))
        );
        assert_eq!(
            parse_hidpp10_battery_status(&[7, 0x00]),
            Some((90, ChargingState::Discharging))
        );
        assert_eq!(
            parse_hidpp10_battery_status(&[3, 0x22]),
            Some((20, ChargingState::Charging))
        );
    }
}
