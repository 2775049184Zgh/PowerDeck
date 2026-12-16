use std::collections::HashMap;
use windows::Win32::Foundation::{HWND, RECT};

use crate::core::model::{AppSnapshot, ChargingState, DeviceId, DeviceInfo, DisplayMode};
use crate::ui::icon_renderer::{IconRenderer, TrayIconSpec};
use crate::win32::notify::TrayIconSlot;
use crate::win32::theme_dpi::ThemeInfo;

const AGGREGATE_ICON_ID: u32 = 1;
const MULTI_ICON_BASE_ID: u32 = 100;

pub struct TrayManager {
    hwnd: HWND,
    callback_msg: u32,
    slots: HashMap<u32, TrayIconSlot>,
    id_to_device: HashMap<u32, Option<DeviceId>>,
    last_render_key: HashMap<u32, (TrayIconSpec, u32, bool, String)>,
}

impl TrayManager {
    pub fn new(hwnd: HWND, callback_msg: u32) -> Self {
        Self {
            hwnd,
            callback_msg,
            slots: HashMap::new(),
            id_to_device: HashMap::new(),
            last_render_key: HashMap::new(),
        }
    }

    pub fn sync(
        &mut self,
        renderer: &IconRenderer,
        snapshot: &AppSnapshot,
        dpi: u32,
        theme: ThemeInfo,
    ) {
        let mut desired: Vec<(u32, Option<DeviceId>, TrayIconSpec, String)> = Vec::new();

        match snapshot.display_mode {
            DisplayMode::SingleAggregate => {
                let primary = snapshot.select_aggregate_device();
                let spec = match primary {
                    Some(dev) => spec_for_device(dev, snapshot),
                    None => TrayIconSpec {
                        level: None,
                        charging: ChargingState::Unknown,
                        is_low: false,
                        is_sleeping: false,
                        style: snapshot.icon_style,
                    },
                };
                let tooltip = build_aggregate_tooltip(snapshot);
                desired.push((
                    AGGREGATE_ICON_ID,
                    primary.map(|d| d.id.clone()),
                    spec,
                    tooltip,
                ));
            }
            DisplayMode::MultiIndependent => {
                let visible = snapshot.visible_devices();
                if visible.is_empty() {
                    let spec = TrayIconSpec {
                        level: None,
                        charging: ChargingState::Unknown,
                        is_low: false,
                        is_sleeping: false,
                        style: snapshot.icon_style,
                    };
                    desired.push((
                        AGGREGATE_ICON_ID,
                        None,
                        spec,
                        "PowerDeck - 暂无无线设备".to_string(),
                    ));
                } else {
                    for (idx, dev) in visible.iter().enumerate() {
                        let uid = MULTI_ICON_BASE_ID + idx as u32;
                        let spec = spec_for_device(dev, snapshot);
                        let tip = build_single_tooltip(dev);
                        desired.push((uid, Some(dev.id.clone()), spec, tip));
                    }
                }
            }
        }

        // Remove stale tray icons no longer in `desired`.
        let desired_ids: Vec<u32> = desired.iter().map(|(id, _, _, _)| *id).collect();
        let stale: Vec<u32> = self
            .slots
            .keys()
            .filter(|k| !desired_ids.contains(k))
            .copied()
            .collect();
        for id in stale {
            self.slots.remove(&id); // Drop calls NIM_DELETE and DestroyIcon
            self.id_to_device.remove(&id);
            self.last_render_key.remove(&id);
        }

        // Update or add desired tray icons (skip WIC/Direct2D re-render when unchanged).
        for (uid, dev_id, spec, tooltip) in desired {
            let key = (spec, dpi, theme.system_uses_light_theme, tooltip.clone());
            if self.last_render_key.get(&uid) == Some(&key) && self.slots.contains_key(&uid) {
                self.id_to_device.insert(uid, dev_id);
                continue;
            }
            let Ok(icon) = renderer.render_tray_icon(&spec, dpi, theme.system_uses_light_theme)
            else {
                continue;
            };
            let slot = self
                .slots
                .entry(uid)
                .or_insert_with(|| TrayIconSlot::new(self.hwnd, uid, self.callback_msg));
            slot.update(icon, &tooltip);
            self.id_to_device.insert(uid, dev_id);
            self.last_render_key.insert(uid, key);
        }

        // Dispatch any pending low-battery notifications via the first active tray icon.
        if !snapshot.pending_notifications.is_empty() {
            if let Some(slot) = self.slots.values().next() {
                for notif in &snapshot.pending_notifications {
                    let body = format!(
                        "{} 电量偏低（剩余 {}%），请及时充电。",
                        notif.device_name, notif.level
                    );
                    slot.show_notification("PowerDeck", &body);
                }
            }
        }
    }

    pub fn on_taskbar_created(&mut self) {
        self.last_render_key.clear();
        for slot in self.slots.values_mut() {
            slot.recreate();
        }
    }

    pub fn get_icon_rect(&self, icon_id: u32) -> Option<RECT> {
        self.slots
            .get(&icon_id)
            .or_else(|| self.slots.values().next())
            .and_then(|s| s.get_rect())
    }

    #[allow(dead_code)]
    pub fn device_for_icon(&self, icon_id: u32) -> Option<&DeviceId> {
        self.id_to_device.get(&icon_id).and_then(|o| o.as_ref())
    }

    pub fn remove_all(&mut self) {
        self.slots.clear();
        self.id_to_device.clear();
        self.last_render_key.clear();
    }
}

fn spec_for_device(dev: &DeviceInfo, snapshot: &AppSnapshot) -> TrayIconSpec {
    TrayIconSpec {
        level: dev.level,
        charging: dev.charging,
        is_low: dev.is_low_battery(snapshot.low_battery_threshold),
        is_sleeping: dev.is_sleeping || !dev.is_connected,
        style: snapshot.icon_style,
    }
}

fn build_single_tooltip(dev: &DeviceInfo) -> String {
    let pct = dev
        .level
        .map(|l| format!("{l}%"))
        .unwrap_or_else(|| "--".into());
    let state = if dev.is_sleeping {
        "休眠中"
    } else if !dev.is_connected {
        "已离线"
    } else {
        dev.charging.status_text()
    };
    if state.is_empty() {
        format!("PowerDeck · {} ({})", dev.display_name(), pct)
    } else {
        format!("PowerDeck · {} ({} · {})", dev.display_name(), pct, state)
    }
}

fn build_aggregate_tooltip(snapshot: &AppSnapshot) -> String {
    let visible = snapshot.visible_devices();
    if visible.is_empty() {
        return "PowerDeck - 暂无已发现无线设备".to_string();
    }
    let mut lines = Vec::new();
    for dev in visible.iter().take(4) {
        let pct = dev
            .level
            .map(|l| format!("{l}%"))
            .unwrap_or_else(|| "--".into());
        let suffix = if dev.charging.is_charging() {
            " ⚡"
        } else if dev.is_sleeping {
            " (休眠)"
        } else {
            ""
        };
        lines.push(format!("{}: {}{}", dev.display_name(), pct, suffix));
    }
    let joined = lines.join("\n");
    // NOTIFYICONDATAW szTip max is 127 UTF-16 chars.
    if joined.chars().count() > 120 {
        joined.chars().take(120).collect()
    } else {
        joined
    }
}
