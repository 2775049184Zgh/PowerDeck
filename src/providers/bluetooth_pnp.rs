use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattCharacteristicUuids, GattClientCharacteristicConfigurationDescriptorValue,
    GattCommunicationStatus, GattDeviceService, GattServiceUuids, GattValueChangedEventArgs,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Get_Parent,
    CM_Locate_DevNodeW, CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT,
    CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_NAME, DEVPROPKEY, DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_BYTE,
    DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING, DEVPROP_TYPE_STRING_LIST,
};

use crate::core::events::{DeviceReading, ProviderEvent};
use crate::core::model::{ChargingState, DeviceCategory, DeviceId, DeviceProtocol};
use crate::providers::{BatteryProvider, ProviderError};
use crate::win32::raii::{from_wide_slice, to_wide_null, ComGuard};

/// DEVPKEY_Device_IsConnected {83DA6326-97A6-4088-9453-A1923F573B29}, 15
const DEVPKEY_DEVICE_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
    pid: 15,
};

/// DEVPKEY_Device_BatteryLevel {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, 2
const DEVPKEY_DEVICE_BATTERY_LEVEL: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};

/// DEVPKEY_Device_ContainerId {8C7ED206-3F8A-4827-B3AB-AE9E1FAEFC6C}, 2
const DEVPKEY_DEVICE_CONTAINER_ID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x8C7ED206_3F8A_4827_B3AB_AE9E1FAEFC6C),
    pid: 2,
};

/// DEVPKEY_Device_HardwareIds {A45C254E-DF1C-4EFD-8020-67D146A850E0}, 3
const DEVPKEY_DEVICE_HARDWARE_IDS: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xA45C254E_DF1C_4EFD_8020_67D146A850E0),
    pid: 3,
};

/// DEVPKEY_Device_Class {A45C254E-DF1C-4EFD-8020-67D146A850E0}, 9
const DEVPKEY_DEVICE_CLASS: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xA45C254E_DF1C_4EFD_8020_67D146A850E0),
    pid: 9,
};

pub struct BluetoothPnpProvider {
    seen_ids: HashSet<DeviceId>,
    enable_gatt: bool,
    gatt_thread: Option<thread::JoinHandle<()>>,
    gatt_stop: Arc<AtomicBool>,
}

impl BluetoothPnpProvider {
    pub fn new(enable_gatt: bool) -> Self {
        Self {
            seen_ids: HashSet::new(),
            enable_gatt,
            gatt_thread: None,
            gatt_stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl BatteryProvider for BluetoothPnpProvider {
    fn name(&self) -> &'static str {
        "BluetoothPnpProvider"
    }

    fn start(
        &mut self,
        tx: Sender<ProviderEvent>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError> {
        if !self.enable_gatt {
            // Pure Win32 CfgMgr32 PnP mode: avoids loading WinRT Bluetooth/Enumeration runtime (~10-15 MB).
            return Ok(());
        }
        let stop = Arc::clone(&self.gatt_stop);
        let handle = thread::Builder::new()
            .name("powerdeck-ble-gatt".into())
            .spawn(move || {
                let _com = ComGuard::init_mta();
                run_winrt_ble_gatt_watcher(tx, shutdown, stop);
            })
            .map_err(|e| ProviderError::Other(e.to_string()))?;
        self.gatt_thread = Some(handle);
        Ok(())
    }

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        let readings = query_bluetooth_pnp_devices();
        let mut current_connected = HashSet::new();

        for reading in readings {
            if !reading.is_connected {
                // Skip offline cached Bluetooth devices that were never connected during this session.
                if self.seen_ids.contains(&reading.id) {
                    let _ = tx.send(ProviderEvent::MarkDisconnected { id: reading.id });
                }
                continue;
            }
            current_connected.insert(reading.id.clone());
            self.seen_ids.insert(reading.id.clone());
            let _ = tx.send(ProviderEvent::Reading(reading));
        }

        // Any previously connected PnP Bluetooth device that disappeared is marked disconnected.
        for old_id in &self.seen_ids {
            if !current_connected.contains(old_id) {
                let _ = tx.send(ProviderEvent::MarkDisconnected { id: old_id.clone() });
            }
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        self.gatt_stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.gatt_thread.take() {
            let _ = h.join();
        }
    }
}

/// Enumerates present Bluetooth / BLE PnP device nodes and reads cached battery properties
/// via CfgMgr32 without establishing active BLE connections.
fn query_bluetooth_pnp_devices() -> Vec<DeviceReading> {
    let (container_categories, container_names) = build_container_metadata_maps();
    let enumerators = ["BTHENUM", "BTHLE", "BTHLEDEVICE"];
    let mut by_key: HashMap<String, DeviceReading> = HashMap::new();
    let now = SystemTime::now();

    for enumerator in enumerators {
        for instance_id in enumerate_device_ids_for_enumerator(enumerator) {
            let Some(devinst) = locate_devnode(&instance_id) else {
                continue;
            };
            let Some(battery) = get_devnode_byte_prop(devinst, &DEVPKEY_DEVICE_BATTERY_LEVEL) else {
                continue;
            };
            if battery > 100 {
                continue;
            }

            let is_connected =
                get_devnode_bool_prop(devinst, &DEVPKEY_DEVICE_IS_CONNECTED).unwrap_or(true);
            let container_guid = get_devnode_guid_prop(devinst, &DEVPKEY_DEVICE_CONTAINER_ID);
            let mut name = resolve_friendly_name(devinst, &instance_id);
            if is_generic_bt_name(&name) {
                if let Some(better) = container_guid.and_then(|g| container_names.get(&g)) {
                    name = better.clone();
                }
            }
            let dedup_key = container_guid
                .map(|g| format!("bt:{g:?}"))
                .unwrap_or_else(|| format!("bt:{}", instance_id.to_lowercase()));

            let hw_category = container_guid
                .and_then(|g| container_categories.get(&g).copied())
                .or_else(|| detect_devnode_category(devinst));

            let reading = DeviceReading {
                id: DeviceId::new(dedup_key.clone()),
                name,
                level: Some(battery),
                charging: ChargingState::Unknown,
                is_connected,
                is_sleeping: !is_connected,
                protocol: DeviceProtocol::Ble,
                category: hw_category,
                timestamp: now,
            };

            // Prefer connected node with a cleaner name if multiple child nodes share a ContainerId.
            by_key
                .entry(dedup_key)
                .and_modify(|existing| {
                    if !existing.is_connected && reading.is_connected {
                        *existing = reading.clone();
                    } else {
                        if is_generic_bt_name(&existing.name) && !is_generic_bt_name(&reading.name) {
                            existing.name = reading.name.clone();
                        }
                        if existing.category.is_none() && reading.category.is_some() {
                            existing.category = reading.category;
                        }
                    }
                })
                .or_insert(reading);
        }
    }

    by_key.into_values().collect()
}

/// Correlates sibling PnP nodes (HID / Mouse / Keyboard / Audio) by ContainerId so any Bluetooth
/// peripheral's true hardware category and clean friendly name are detected even when its battery
/// node has a generic class or service name.
fn build_container_metadata_maps() -> (HashMap<GUID, DeviceCategory>, HashMap<GUID, String>) {
    let mut cat_map: HashMap<GUID, DeviceCategory> = HashMap::new();
    let mut name_map: HashMap<GUID, String> = HashMap::new();
    for enumerator in ["HID", "BTHENUM", "BTHLE", "BTHLEDEVICE", "SWD"] {
        for instance_id in enumerate_device_ids_for_enumerator(enumerator) {
            let Some(devinst) = locate_devnode(&instance_id) else {
                continue;
            };
            let Some(container) = get_devnode_guid_prop(devinst, &DEVPKEY_DEVICE_CONTAINER_ID) else {
                continue;
            };

            if let Some(node_name) = get_devnode_string_prop(devinst, &DEVPKEY_NAME) {
                if !is_generic_bt_name(&node_name) {
                    name_map
                        .entry(container)
                        .and_modify(|existing| {
                            if node_name.len() < existing.len() && node_name.len() >= 3 {
                                *existing = node_name.clone();
                            }
                        })
                        .or_insert(node_name);
                }
            }

            let Some(cat) = detect_devnode_category(devinst) else {
                continue;
            };
            // Mouse / Keyboard / Gamepad take precedence over generic Audio endpoints.
            cat_map
                .entry(container)
                .and_modify(|existing| {
                    if *existing == DeviceCategory::Headset
                        && matches!(
                            cat,
                            DeviceCategory::Mouse | DeviceCategory::Keyboard | DeviceCategory::Gamepad
                        )
                    {
                        *existing = cat;
                    }
                })
                .or_insert(cat);
        }
    }
    (cat_map, name_map)
}

fn detect_devnode_category(devinst: u32) -> Option<DeviceCategory> {
    if let Some(cls) = get_devnode_string_prop(devinst, &DEVPKEY_DEVICE_CLASS) {
        match cls.to_lowercase().as_str() {
            "mouse" => return Some(DeviceCategory::Mouse),
            "keyboard" => return Some(DeviceCategory::Keyboard),
            "audioendpoint" | "media" => return Some(DeviceCategory::Headset),
            _ => {}
        }
    }
    if let Some(hw_ids) = get_devnode_string_list_prop(devinst, &DEVPKEY_DEVICE_HARDWARE_IDS) {
        let joined = hw_ids.join(" ").to_uppercase();
        if joined.contains("HID_DEVICE_SYSTEM_MOUSE") || joined.contains("UP:0001_U:0002") {
            return Some(DeviceCategory::Mouse);
        }
        if joined.contains("HID_DEVICE_SYSTEM_KEYBOARD") || joined.contains("UP:0001_U:0006") {
            return Some(DeviceCategory::Keyboard);
        }
        if joined.contains("HID_DEVICE_SYSTEM_GAME") || joined.contains("UP:0001_U:0005") {
            return Some(DeviceCategory::Gamepad);
        }
    }
    None
}

fn get_devnode_string_list_prop(devinst: u32, key: &DEVPROPKEY) -> Option<Vec<String>> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut size = 0u32;
    let _ = unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut prop_type, None, &mut size, 0) };
    if size < 2 || size > 8192 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if cr != CR_SUCCESS
        || (prop_type != DEVPROP_TYPE_STRING_LIST && prop_type != DEVPROP_TYPE_STRING)
    {
        return None;
    }
    let wide: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < wide.len() {
        if wide[start] == 0 {
            break;
        }
        let end = wide[start..]
            .iter()
            .position(|&c| c == 0)
            .map(|p| start + p)
            .unwrap_or(wide.len());
        if end > start {
            out.push(String::from_utf16_lossy(&wide[start..end]));
        }
        start = end + 1;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn enumerate_device_ids_for_enumerator(enumerator: &str) -> Vec<String> {
    let filter_wide = to_wide_null(enumerator);
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut len = 0u32;
    let cr = unsafe {
        CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR(filter_wide.as_ptr()), flags)
    };
    if cr != CR_SUCCESS || len <= 1 {
        return Vec::new();
    }

    let mut buf = vec![0u16; len as usize];
    let cr = unsafe { CM_Get_Device_ID_ListW(PCWSTR(filter_wide.as_ptr()), &mut buf, flags) };
    if cr != CR_SUCCESS {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        if buf[start] == 0 {
            break;
        }
        let end = buf[start..]
            .iter()
            .position(|&c| c == 0)
            .map(|p| start + p)
            .unwrap_or(buf.len());
        if end > start {
            out.push(String::from_utf16_lossy(&buf[start..end]));
        }
        start = end + 1;
    }
    out
}

fn locate_devnode(instance_id: &str) -> Option<u32> {
    let mut wide = to_wide_null(instance_id);
    let mut devinst = 0u32;
    let cr = unsafe {
        CM_Locate_DevNodeW(
            &mut devinst,
            PCWSTR(wide.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if cr == CR_SUCCESS {
        Some(devinst)
    } else {
        None
    }
}

fn get_devnode_byte_prop(devinst: u32, key: &DEVPROPKEY) -> Option<u8> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut val = 0u8;
    let mut size = 1u32;
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(&mut val as *mut u8),
            &mut size,
            0,
        )
    };
    if cr == CR_SUCCESS && prop_type == DEVPROP_TYPE_BYTE && size == 1 {
        Some(val)
    } else {
        None
    }
}

fn get_devnode_bool_prop(devinst: u32, key: &DEVPROPKEY) -> Option<bool> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut val = 0u8;
    let mut size = 1u32;
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(&mut val as *mut u8),
            &mut size,
            0,
        )
    };
    if cr == CR_SUCCESS && prop_type == DEVPROP_TYPE_BOOLEAN && size == 1 {
        Some(val != 0)
    } else {
        None
    }
}

/// Windows local PC base container GUID `{00000000-0000-0000-FFFF-FFFFFFFFFFFF}`.
const GUID_CONTAINERID_LOCAL_PC: GUID =
    GUID::from_u128(0x00000000_0000_0000_FFFF_FFFFFFFFFFFF);

fn get_devnode_guid_prop(devinst: u32, key: &DEVPROPKEY) -> Option<GUID> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut val = GUID::zeroed();
    let mut size = std::mem::size_of::<GUID>() as u32;
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(&mut val as *mut GUID as *mut u8),
            &mut size,
            0,
        )
    };
    if cr == CR_SUCCESS
        && prop_type == DEVPROP_TYPE_GUID
        && val != GUID::zeroed()
        && val != GUID_CONTAINERID_LOCAL_PC
    {
        Some(val)
    } else {
        None
    }
}

fn get_devnode_string_prop(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut size = 0u32;
    let _ = unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut prop_type, None, &mut size, 0) };
    if size < 2 || size > 4096 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if cr != CR_SUCCESS || prop_type != DEVPROP_TYPE_STRING {
        return None;
    }
    let wide: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let s = from_wide_slice(&wide).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn resolve_friendly_name(devinst: u32, fallback_id: &str) -> String {
    let leaf = get_devnode_string_prop(devinst, &DEVPKEY_NAME);
    if let Some(ref name) = leaf {
        if !is_generic_bt_name(name) {
            return name.clone();
        }
    }

    // Walk up up to two parent levels to reach the actual Bluetooth device friendly name.
    let mut cur = devinst;
    for _ in 0..2 {
        let mut parent = 0u32;
        if unsafe { CM_Get_Parent(&mut parent, cur, 0) } != CR_SUCCESS {
            break;
        }
        if let Some(parent_name) = get_devnode_string_prop(parent, &DEVPKEY_NAME) {
            if !is_generic_bt_name(&parent_name) {
                return parent_name;
            }
        }
        cur = parent;
    }

    leaf.unwrap_or_else(|| format!("Bluetooth Device ({fallback_id})"))
}

fn is_generic_bt_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("battery service")
        || lower.contains("gatt")
        || lower.contains("hid device")
        || lower.contains("hid-compliant")
        || lower.contains("hands-free")
        || lower.contains("avrcp")
        || lower.contains("a2dp")
        || lower.contains("device information")
        || lower.contains("generic attribute")
        || lower.contains("bluetooth peripheral")
        || lower.starts_with("bluetooth le generic")
        || lower.starts_with("hid ")
        || lower == "microsoft bluetooth enumerator"
        || lower == "microsoft bluetooth le enumerator"
}

/// Secondary WinRT BLE GATT channel: subscribes to standard Battery Service (0x180F / 0x2A19)
/// ValueChanged notifications via native WinRT callbacks (zero Tokio overhead).
fn run_winrt_ble_gatt_watcher(
    tx: Sender<ProviderEvent>,
    shutdown: Arc<AtomicBool>,
    local_stop: Arc<AtomicBool>,
) {
    struct SubscribedGatt {
        _service: GattDeviceService,
        _characteristic: GattCharacteristic,
    }

    let mut subscriptions: HashMap<String, SubscribedGatt> = HashMap::new();

    while !shutdown.load(Ordering::Relaxed) && !local_stop.load(Ordering::Relaxed) {
        if let Ok(battery_uuid) = GattServiceUuids::Battery() {
            if let Ok(selector) = GattDeviceService::GetDeviceSelectorFromUuid(battery_uuid) {
                if let Ok(op) = DeviceInformation::FindAllAsyncAqsFilter(&selector) {
                    if let Ok(list) = op.get() {
                        if let Ok(count) = list.Size() {
                            for i in 0..count {
                                if shutdown.load(Ordering::Relaxed) || local_stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let Ok(info) = list.GetAt(i) else {
                                    continue;
                                };
                                let Ok(svc_id) = info.Id() else {
                                    continue;
                                };
                                let svc_id_str = svc_id.to_string();
                                if subscriptions.contains_key(&svc_id_str) {
                                    continue;
                                }
                                let name = info
                                    .Name()
                                    .map(|n| n.to_string())
                                    .unwrap_or_else(|_| "BLE Battery Device".into());

                                if let Some(sub) = subscribe_gatt_service(&svc_id, &svc_id_str, &name, &tx) {
                                    subscriptions.insert(
                                        svc_id_str,
                                        SubscribedGatt {
                                            _service: sub.0,
                                            _characteristic: sub.1,
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // Rescan for newly paired BLE GATT services every 90 seconds, checking shutdown frequently.
        for _ in 0..180 {
            if shutdown.load(Ordering::Relaxed) || local_stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    // Explicitly close GATT services on shutdown to release BLE handles cleanly.
    for (_, sub) in subscriptions.drain() {
        let _ = sub._service.Close();
    }
}

fn subscribe_gatt_service(
    svc_id: &HSTRING,
    svc_id_str: &str,
    device_name: &str,
    tx: &Sender<ProviderEvent>,
) -> Option<(GattDeviceService, GattCharacteristic)> {
    let service = GattDeviceService::FromIdAsync(svc_id).ok()?.get().ok()?;
    let char_uuid = GattCharacteristicUuids::BatteryLevel().ok()?;
    let chars_res = service
        .GetCharacteristicsForUuidAsync(char_uuid)
        .ok()?
        .get()
        .ok()?;
    if chars_res.Status().ok()? != GattCommunicationStatus::Success {
        let _ = service.Close();
        return None;
    }
    let chars = chars_res.Characteristics().ok()?;
    if chars.Size().ok()? == 0 {
        let _ = service.Close();
        return None;
    }
    let characteristic = chars.GetAt(0).ok()?;

    let ble_device = service.DeviceId().ok().and_then(|id| {
        windows::Devices::Bluetooth::BluetoothLEDevice::FromIdAsync(&id)
            .ok()?
            .get()
            .ok()
    });
    let gatt_category = ble_device
        .as_ref()
        .and_then(|d| d.Appearance().ok())
        .and_then(|a| a.RawValue().ok())
        .and_then(ble_appearance_to_category);

    let clean_name = if is_generic_bt_name(device_name) {
        ble_device
            .as_ref()
            .and_then(|d| d.Name().ok())
            .map(|n| n.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| device_name.to_string())
    } else {
        device_name.to_string()
    };

    let dev_id = DeviceId::new(format!("ble-gatt:{}", svc_id_str.to_lowercase()));

    // Initial cached read.
    if let Ok(read_op) = characteristic.ReadValueAsync() {
        if let Ok(read_res) = read_op.get() {
            if read_res.Status().ok() == Some(GattCommunicationStatus::Success) {
                if let Ok(buf) = read_res.Value() {
                    if let Some(level) = read_first_byte_from_ibuffer(&buf) {
                        let _ = tx.send(ProviderEvent::Reading(DeviceReading {
                            id: dev_id.clone(),
                            name: clean_name.clone(),
                            level: Some(level.min(100)),
                            charging: ChargingState::Unknown,
                            is_connected: true,
                            is_sleeping: false,
                            protocol: DeviceProtocol::Ble,
                            category: gatt_category,
                            timestamp: SystemTime::now(),
                        }));
                    }
                }
            }
        }
    }

    // Subscribe to ValueChanged notifications if supported.
    let tx_cb = tx.clone();
    let id_cb = dev_id;
    let name_cb = clean_name;
    let cat_cb = gatt_category;
    let handler = TypedEventHandler::<GattCharacteristic, GattValueChangedEventArgs>::new(
        move |_sender, args| {
            if let Some(args) = args {
                if let Ok(buf) = args.CharacteristicValue() {
                    if let Some(level) = read_first_byte_from_ibuffer(&buf) {
                        let _ = tx_cb.send(ProviderEvent::Reading(DeviceReading {
                            id: id_cb.clone(),
                            name: name_cb.clone(),
                            level: Some(level.min(100)),
                            charging: ChargingState::Unknown,
                            is_connected: true,
                            is_sleeping: false,
                            protocol: DeviceProtocol::Ble,
                            category: cat_cb,
                            timestamp: SystemTime::now(),
                        }));
                    }
                }
            }
            Ok(())
        },
    );
    let _ = characteristic.ValueChanged(&handler);
    if let Ok(cccd_op) = characteristic.WriteClientCharacteristicConfigurationDescriptorAsync(
        GattClientCharacteristicConfigurationDescriptorValue::Notify,
    ) {
        let _ = cccd_op.get();
    }

    Some((service, characteristic))
}

fn read_first_byte_from_ibuffer(buf: &windows::Storage::Streams::IBuffer) -> Option<u8> {
    if buf.Length().ok()? == 0 {
        return None;
    }
    let reader = DataReader::FromBuffer(buf).ok()?;
    reader.ReadByte().ok()
}

fn ble_appearance_to_category(appearance: u16) -> Option<DeviceCategory> {
    // Bluetooth SIG Assigned Numbers: Appearance values
    match appearance {
        0x03C1 => Some(DeviceCategory::Keyboard),
        0x03C2 | 0x03C8 => Some(DeviceCategory::Mouse), // Mouse / Touchpad
        0x03C3 | 0x03C4 => Some(DeviceCategory::Gamepad),
        0x0840..=0x084F | 0x0940..=0x094F => Some(DeviceCategory::Headset), // Audio Sink / Wearable Audio
        _ => None,
    }
}
