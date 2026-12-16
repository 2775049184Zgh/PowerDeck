use serde::{Deserialize, Serialize};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl DeviceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceProtocol {
    Ble,
    Hid24G,
    Gamepad,
    CustomHid,
}

impl DeviceProtocol {
    pub fn badge_text(self) -> &'static str {
        match self {
            Self::Ble => "BLE",
            Self::Hid24G => "2.4G",
            Self::Gamepad => "Gamepad",
            Self::CustomHid => "HID",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChargingState {
    #[default]
    Discharging,
    Charging,
    Full,
    Unknown,
}

impl ChargingState {
    pub fn is_charging(self) -> bool {
        matches!(self, Self::Charging)
    }

    pub fn status_text(self) -> &'static str {
        match self {
            Self::Discharging => "使用中",
            Self::Charging => "充电中",
            Self::Full => "已充满",
            Self::Unknown => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode {
    SingleAggregate,
    MultiIndependent,
}

impl Default for DisplayMode {
    fn default() -> Self {
        Self::SingleAggregate
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconStyle {
    Number,
    BatteryBar,
}

impl Default for IconStyle {
    fn default() -> Self {
        Self::Number
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomHidRule {
    pub name: String,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub report_id: u8,
    pub byte_offset: usize,
    #[serde(default = "default_bitmask")]
    pub bitmask: u8,
    pub scale_max: u8,
    #[serde(default)]
    pub charging_byte_offset: Option<usize>,
    #[serde(default)]
    pub charging_bitmask: Option<u8>,
}

fn default_bitmask() -> u8 {
    0xFF
}

impl CustomHidRule {
    pub fn device_id(&self) -> DeviceId {
        DeviceId(format!(
            "custom:{:04x}:{:04x}:{:04x}:{}",
            self.vid, self.pid, self.usage_page, self.report_id
        ))
    }

    pub fn parse_report(&self, report: &[u8]) -> Option<(u8, ChargingState)> {
        if report.is_empty() {
            return None;
        }
        if self.report_id != 0 && report[0] != self.report_id {
            return None;
        }
        let raw_byte = *report.get(self.byte_offset)?;
        let masked = raw_byte & self.bitmask;
        let shift = self.bitmask.trailing_zeros();
        let val = masked >> shift;
        let scale = self.scale_max.max(1);
        if val > scale {
            return None;
        }
        let pct = ((val as u32 * 100) / (scale as u32)).min(100) as u8;

        let charging = match (self.charging_byte_offset, self.charging_bitmask) {
            (Some(off), Some(mask)) if mask != 0 => {
                if let Some(&b) = report.get(off) {
                    if (b & mask) != 0 {
                        ChargingState::Charging
                    } else {
                        ChargingState::Discharging
                    }
                } else {
                    ChargingState::Unknown
                }
            }
            _ => ChargingState::Discharging,
        };

        Some((pct, charging))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceCategory {
    Mouse,
    Keyboard,
    Headset,
    Gamepad,
    Generic,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub alias: Option<String>,
    pub level: Option<u8>,
    pub charging: ChargingState,
    pub is_connected: bool,
    pub is_sleeping: bool,
    pub protocol: DeviceProtocol,
    pub detected_category: Option<DeviceCategory>,
    pub category_override: Option<DeviceCategory>,
    pub last_updated: SystemTime,
}

impl DeviceInfo {
    pub fn display_name(&self) -> &str {
        self.alias
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.name)
    }

    pub fn category(&self) -> DeviceCategory {
        if let Some(ov) = self.category_override {
            return ov;
        }
        if let Some(hw) = self.detected_category {
            if hw != DeviceCategory::Generic {
                return hw;
            }
        }
        if self.protocol == DeviceProtocol::Gamepad {
            return DeviceCategory::Gamepad;
        }
        infer_category_from_name(&self.name, self.alias.as_deref())
    }

    pub fn is_low_battery(&self, threshold: u8) -> bool {
        threshold > 0
            && !self.charging.is_charging()
            && self.level.is_some_and(|lvl| lvl <= threshold)
    }

    pub fn format_relative_time(&self, now: SystemTime) -> String {
        let elapsed_secs = now
            .duration_since(self.last_updated)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let time_desc = if elapsed_secs < 60 {
            "刚刚更新".to_string()
        } else if elapsed_secs < 3600 {
            format!("{}分钟前", elapsed_secs / 60)
        } else {
            format!("{}小时前", elapsed_secs / 3600)
        };

        if self.is_sleeping {
            format!("休眠中 · {time_desc}")
        } else if !self.is_connected {
            format!("已离线 · {time_desc}")
        } else {
            time_desc
        }
    }
}

#[derive(Debug, Clone)]
pub struct LowBatteryNotification {
    #[allow(dead_code)]
    pub device_id: DeviceId,
    pub device_name: String,
    pub level: u8,
}

#[derive(Debug, Clone)]
pub struct AppSnapshot {
    pub devices: Vec<DeviceInfo>,
    pub hidden_devices: Vec<DeviceId>,
    pub display_mode: DisplayMode,
    pub icon_style: IconStyle,
    pub pinned_device_id: Option<DeviceId>,
    pub low_battery_threshold: u8,
    pub autostart: bool,
    pub taskbar_bar_enabled: bool,
    pub taskbar_show_all: bool,
    pub taskbar_offset_x: i32,
    pub enable_ble_gatt: bool,
    pub pending_notifications: Vec<LowBatteryNotification>,
}

impl AppSnapshot {
    pub fn visible_devices(&self) -> Vec<&DeviceInfo> {
        self.devices
            .iter()
            .filter(|d| !self.hidden_devices.contains(&d.id))
            .collect()
    }

    /// Selects the single primary device for SingleAggregate tray mode:
    /// 1. User-pinned visible device (if present).
    /// 2. Lowest-battery active connected device.
    /// 3. Lowest-battery device with a known level (including sleeping).
    /// 4. First visible device.
    pub fn select_aggregate_device(&self) -> Option<&DeviceInfo> {
        let visible = self.visible_devices();
        if visible.is_empty() {
            return None;
        }
        if let Some(ref pinned) = self.pinned_device_id {
            if let Some(found) = visible.iter().find(|d| &d.id == pinned) {
                return Some(*found);
            }
        }
        if let Some(best_online) = visible
            .iter()
            .filter(|d| d.is_connected && !d.is_sleeping && d.level.is_some())
            .min_by_key(|d| d.level.unwrap_or(u8::MAX))
        {
            return Some(*best_online);
        }
        if let Some(best_known) = visible
            .iter()
            .filter(|d| d.level.is_some())
            .min_by_key(|d| d.level.unwrap_or(u8::MAX))
        {
            return Some(*best_known);
        }
        visible.first().copied()
    }
}

pub fn infer_category_from_name(name: &str, alias: Option<&str>) -> DeviceCategory {
    let text = format!(
        "{} {}",
        name.to_lowercase(),
        alias.unwrap_or("").to_lowercase()
    );
    if [
        "mouse", "鼠标", "superlight", "gpw", "mx master", "mx anywhere", "mx vertical",
        "mx ergo", "pebble", "signature m", "m650", "m590", "m330", "m240", "m185", "m720",
        "m705", "m510", "performance mx", "viper", "deathadder", "basilisk", "orochi", "cobra",
        "naga", "pro click", "hyperpolling", "aerox", "prime", "rival", "dark core", "harpoon",
        "ironclaw", "sabre", "katar", "scimitar", "m75", "pulsefire", "g304", "g305", "g309",
        "g502", "g903", "g703", "g604", "g pro", "lift", "gladius", "harpe", "keris", "chakram",
        "spatha", "lamzu", "pulsar", "sora", "vxe", "atk", "vgn", "dragonfly", "mchose",
        "darmoshark", "zaopin", "delux", "rapoo", "vt3", "vt7", "vt9", "vt1", "mt760", "kysona",
        "ajazz", "ninjutso", "zowie", "finalmouse", "wlmouse", "trackball", "touchpad",
        "trackpad", "magic mouse", "inphic", "scorp",
    ]
    .iter()
    .any(|k| text.contains(k))
    {
        return DeviceCategory::Mouse;
    }
    if [
        "keyboard", "键盘", "keychron", "nuphy", "hhkb", "g915", "g913", "g715", "g515",
        "mx keys", "mx mechanical", "k270", "k380", "k400", "k520", "k580", "k780", "k800",
        "k860", "blackwidow", "huntsman", "deathstalker", "pro type", "apex pro", "k57", "k63",
        "k70", "azoth", "falchion", "strix scope", "wooting", "rainy", "epomaker", "akko",
        "monsgeek", "lofree", "filco", "leopold", "realforce", "mechanical", "kbd", "anne pro",
        "niz", "varmilo", "keycap", "magic keyboard",
    ]
    .iter()
    .any(|k| text.contains(k))
    {
        return DeviceCategory::Keyboard;
    }
    if [
        "headset", "headphone", "earbud", "earphone", "airpods", "buds", "freebuds", "wh-",
        "wf-", "inzone", "pulse 3d", "pulse elite", "bose", "quietcomfort", "sennheiser",
        "momentum", "beats", "jabra", "barracuda", "blackshark", "kraken", "nari", "kaira",
        "arctis", "nova ", "virtuoso", "hs70", "hs80", "void", "cloud", "g733", "g735", "g535",
        "g435", "g935", "pro x 2", "rog delta", "cetra", "耳机", "头戴", "耳塞", "音箱",
        "speaker", "audio", "hands-free", "marshall", "sony", "edifier", "oppo enco", "xiaomi",
        "soundcore", "anker", "jbl", "b&o", "beoplay", "shokz",
    ]
    .iter()
    .any(|k| text.contains(k))
    {
        return DeviceCategory::Headset;
    }
    if [
        "xbox", "dualsense", "dualshock", "switch pro", "joy-con", "joycon", "nintendo",
        "controller", "gamepad", "手柄", "8bitdo", "flydigi", "gamesir", "gulikit", "betop",
        "beitong", "wolverine", "scuf", "pro controller",
    ]
    .iter()
    .any(|k| text.contains(k))
    {
        return DeviceCategory::Gamepad;
    }
    DeviceCategory::Generic
}
