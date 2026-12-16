use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::core::events::{DeviceReading, ProbeCandidate, ProbeEvent, ProviderEvent};
use crate::core::model::{CustomHidRule, DeviceProtocol};
use crate::win32::hid::{enumerate_hid_devices, HidDeviceInfo, HidHandle};
use crate::win32::raii::OwnedHandle;

/// Evaluates user-saved CustomHidRules during regular polling cycles.
pub struct CustomHidRuleProvider {
    rules: Vec<CustomHidRule>,
}

impl CustomHidRuleProvider {
    pub fn new(rules: Vec<CustomHidRule>) -> Self {
        Self { rules }
    }

    pub fn update_rules(&mut self, rules: Vec<CustomHidRule>) {
        self.rules = rules;
    }

    pub fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), String> {
        if self.rules.is_empty() {
            return Ok(());
        }
        let devices = enumerate_hid_devices();
        let now = SystemTime::now();

        for rule in &self.rules {
            let Some(dev) = devices.iter().find(|d| {
                d.vid == rule.vid && d.pid == rule.pid && d.usage_page == rule.usage_page
            }) else {
                let _ = tx.send(ProviderEvent::MarkSleeping {
                    id: rule.device_id(),
                });
                continue;
            };

            let Ok(handle) = HidHandle::open_read_only(&dev.path) else {
                continue;
            };

            let mut parsed = None;

            // Try Feature Report first if supported.
            if dev.feature_report_len > rule.byte_offset {
                let mut fbuf = vec![0u8; dev.feature_report_len];
                fbuf[0] = rule.report_id;
                if handle.get_feature(&mut fbuf).is_ok() {
                    parsed = rule.parse_report(&fbuf);
                }
            }

            // Fallback to short non-blocking Input Report read.
            if parsed.is_none() && dev.input_report_len > rule.byte_offset {
                let mut ibuf = vec![0u8; dev.input_report_len];
                if let Ok(n) = handle.read_report(&mut ibuf, 150, None) {
                    parsed = rule.parse_report(&ibuf[..n]);
                }
            }

            if let Some((level, charging)) = parsed {
                let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                    id: rule.device_id(),
                    name: rule.name.clone(),
                    level: Some(level),
                    charging,
                    is_connected: true,
                    is_sleeping: false,
                    protocol: DeviceProtocol::CustomHid,
                    category: None,
                    timestamp: now,
                }));
            } else {
                let _ = tx.send(ProviderEvent::MarkSleeping {
                    id: rule.device_id(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ObservedPacket {
    pub report_id: u8,
    pub bytes: Vec<u8>,
}

/// Pure, testable report diffing algorithm: filters out constant bytes and noisy jitter bytes,
/// identifying candidate battery offsets/bitmasks falling in 0..=100 or 0..=10.
pub fn analyze_report_history(
    device_name: &str,
    vid: u16,
    pid: u16,
    usage_page: u16,
    packets: &[ObservedPacket],
) -> Vec<ProbeCandidate> {
    if packets.len() < 2 {
        return Vec::new();
    }

    let mut by_report: HashMap<u8, Vec<&[u8]>> = HashMap::new();
    for pkt in packets {
        by_report
            .entry(pkt.report_id)
            .or_default()
            .push(pkt.bytes.as_slice());
    }

    let mut candidates = Vec::new();
    for (report_id, frames) in by_report {
        if frames.len() < 2 {
            continue;
        }
        let min_len = frames.iter().map(|f| f.len()).min().unwrap_or(0);
        // Byte 0 is Report ID; inspect payload bytes 1..min_len.
        for offset in 1..min_len {
            let mut changes = 0u32;
            let mut distinct = HashSet::new();
            let mut prev = frames[0][offset];
            distinct.insert(prev);

            for frame in &frames[1..] {
                let cur = frame[offset];
                if cur != prev {
                    changes += 1;
                    prev = cur;
                }
                distinct.insert(cur);
            }

            // Skip constant bytes (no change) and high-frequency jitter (mouse coordinates / timers).
            if changes == 0 || changes > 12 || distinct.len() > 10 {
                continue;
            }

            let latest = frames[frames.len() - 1][offset];

            // Test common encodings: full byte (0xFF), 7-bit (0x7F), low nibble (0x0F).
            let masks: &[(u8, u8)] = &[(0xFF, 100), (0x7F, 100), (0x0F, 10)];
            for &(mask, default_scale) in masks {
                let all_fit = frames.iter().all(|f| {
                    let v = (f[offset] & mask) >> mask.trailing_zeros();
                    v <= default_scale
                });
                if !all_fit {
                    continue;
                }
                let current_val = (latest & mask) >> mask.trailing_zeros();
                if current_val == 0 {
                    continue;
                }
                let scale_max = if default_scale == 100
                    && frames
                        .iter()
                        .all(|f| ((f[offset] & mask) >> mask.trailing_zeros()) <= 10)
                    && mask == 0x0F
                {
                    10
                } else {
                    default_scale
                };

                candidates.push(ProbeCandidate {
                    device_name: device_name.to_string(),
                    vid,
                    pid,
                    usage_page,
                    report_id,
                    byte_offset: offset,
                    bitmask: mask,
                    current_raw: current_val,
                    suggested_scale_max: scale_max,
                    change_count: changes,
                });
                break; // Prefer the widest clean mask per byte offset.
            }
        }
    }

    candidates.sort_by(|a, b| {
        a.change_count
            .cmp(&b.change_count)
            .then_with(|| b.current_raw.cmp(&a.current_raw))
    });
    candidates
}

/// Runs the 30-second universal HID protocol sniffing session for UsagePage >= 0xFF00 devices.
pub fn start_probe_session(
    tx: Sender<ProbeEvent>,
    cancel: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("powerdeck-hid-probe".into())
        .spawn(move || {
            let targets: Vec<HidDeviceInfo> = enumerate_hid_devices()
                .into_iter()
                .filter(|d| d.usage_page >= 0xFF00 && d.input_report_len >= 2)
                .collect();

            let _ = tx.send(ProbeEvent::Started {
                device_count: targets.len(),
            });

            if targets.is_empty() {
                let _ = tx.send(ProbeEvent::Finished {
                    candidates: Vec::new(),
                });
                return;
            }

            let Ok(stop_event) = OwnedHandle::create_manual_event(false) else {
                let _ = tx.send(ProbeEvent::Error("无法创建事件句柄".into()));
                return;
            };
            let stop_arc = Arc::new(stop_event);
            let history: Arc<Mutex<HashMap<String, (HidDeviceInfo, Vec<ObservedPacket>)>>> =
                Arc::new(Mutex::new(HashMap::new()));

            let mut workers = Vec::new();
            for dev in targets {
                let dev_clone = dev.clone();
                let hist_clone = Arc::clone(&history);
                let stop_clone = Arc::clone(&stop_arc);
                let cancel_clone = Arc::clone(&cancel);

                if let Ok(worker) = thread::Builder::new()
                    .name("powerdeck-probe-dev".into())
                    .spawn(move || {
                        let Ok(handle) = HidHandle::open_read_only(&dev_clone.path) else {
                            return;
                        };
                        let mut buf = vec![0u8; dev_clone.input_report_len.max(64)];

                        // Initial feature report snapshot if available.
                        if dev_clone.feature_report_len >= 2 {
                            let mut fbuf = vec![0u8; dev_clone.feature_report_len];
                            if handle.get_feature(&mut fbuf).is_ok() {
                                if let Ok(mut map) = hist_clone.lock() {
                                    let entry = map
                                        .entry(dev_clone.path.clone())
                                        .or_insert_with(|| (dev_clone.clone(), Vec::new()));
                                    entry.1.push(ObservedPacket {
                                        report_id: fbuf[0],
                                        bytes: fbuf,
                                    });
                                }
                            }
                        }

                        while !cancel_clone.load(Ordering::Relaxed) {
                            match handle.read_report(&mut buf, 400, Some(stop_clone.raw())) {
                                Ok(n) if n >= 2 => {
                                    if let Ok(mut map) = hist_clone.lock() {
                                        let entry = map
                                            .entry(dev_clone.path.clone())
                                            .or_insert_with(|| (dev_clone.clone(), Vec::new()));
                                        if entry.1.len() < 120 {
                                            entry.1.push(ObservedPacket {
                                                report_id: buf[0],
                                                bytes: buf[..n].to_vec(),
                                            });
                                        }
                                    }
                                }
                                Err(crate::win32::hid::HidError::Timeout) => continue,
                                _ => break,
                            }
                        }
                    })
                {
                    workers.push(worker);
                }
            }

            let duration_secs = 30u32;
            let start_time = Instant::now();
            while !cancel.load(Ordering::Relaxed) {
                let elapsed = start_time.elapsed().as_secs() as u32;
                let remaining = duration_secs.saturating_sub(elapsed);
                let candidates = collect_all_candidates(&history);
                let _ = tx.send(ProbeEvent::Tick {
                    remaining_secs: remaining,
                    candidates,
                });
                if remaining == 0 {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }

            cancel.store(true, Ordering::SeqCst);
            stop_arc.set_event();
            for w in workers {
                let _ = w.join();
            }

            let final_candidates = collect_all_candidates(&history);
            let _ = tx.send(ProbeEvent::Finished {
                candidates: final_candidates,
            });
        })
        .expect("failed to spawn HID probe thread")
}

fn collect_all_candidates(
    history: &Arc<Mutex<HashMap<String, (HidDeviceInfo, Vec<ObservedPacket>)>>>,
) -> Vec<ProbeCandidate> {
    let mut all = Vec::new();
    if let Ok(map) = history.lock() {
        for (dev, pkts) in map.values() {
            all.extend(analyze_report_history(
                &dev.display_name(),
                dev.vid,
                dev.pid,
                dev.usage_page,
                pkts,
            ));
        }
    }
    all.truncate(20);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_filters_constant_and_noisy_bytes_and_locks_battery_offset() {
        let mut packets = Vec::new();
        for i in 0..16u8 {
            // Byte 1: constant (0xAA)
            // Byte 2: noisy counter (changes every packet -> 15 changes -> filtered out)
            // Byte 3: battery drops once from 78 to 77 -> locked!
            let battery = if i < 8 { 78 } else { 77 };
            packets.push(ObservedPacket {
                report_id: 0x01,
                bytes: vec![0x01, 0xAA, i.wrapping_mul(17), battery, 0x00],
            });
        }

        let candidates = analyze_report_history("Custom 2.4G KB", 0x1234, 0x5678, 0xFF00, &packets);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].byte_offset, 3);
        assert_eq!(candidates[0].current_raw, 77);
        assert_eq!(candidates[0].suggested_scale_max, 100);
        assert_eq!(candidates[0].estimated_percent(), 77);
    }

    #[test]
    fn custom_hid_rule_parses_percentage_and_charging_bit() {
        let rule = CustomHidRule {
            name: "Wireless KB".into(),
            vid: 0x1234,
            pid: 0x5678,
            usage_page: 0xFF00,
            report_id: 0x01,
            byte_offset: 4,
            bitmask: 0x7F,
            scale_max: 100,
            charging_byte_offset: Some(4),
            charging_bitmask: Some(0x80),
        };
        // 0x80 | 64 = 192 -> 64% charging
        let parsed = rule.parse_report(&[0x01, 0, 0, 0, 0x80 | 64]);
        assert_eq!(parsed, Some((64, crate::core::model::ChargingState::Charging)));
    }
}
