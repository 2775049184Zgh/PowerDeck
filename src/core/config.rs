use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::core::model::{CustomHidRule, DeviceCategory, DeviceId, DisplayMode, IconStyle};
use crate::win32::notify::{
    atomic_write_file, get_roaming_appdata_dir, is_autostart_enabled, set_autostart,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub display_mode: DisplayMode,
    #[serde(default)]
    pub pinned_device_id: Option<DeviceId>,
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_idle_pause_secs")]
    pub idle_pause_secs: u64,
    #[serde(default = "default_low_battery_threshold")]
    pub low_battery_threshold: u8,
    #[serde(default)]
    pub icon_style: IconStyle,
    #[serde(default = "default_true")]
    pub taskbar_bar_enabled: bool,
    #[serde(default = "default_true")]
    pub taskbar_show_all: bool,
    #[serde(default)]
    pub taskbar_offset_x: i32,
    #[serde(default)]
    pub enable_ble_gatt: bool,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub category_overrides: BTreeMap<String, DeviceCategory>,
    #[serde(default)]
    pub hidden_devices: Vec<DeviceId>,
    #[serde(default)]
    pub custom_hid_rules: Vec<CustomHidRule>,
}

fn default_schema_version() -> u32 {
    1
}
fn default_poll_interval_secs() -> u64 {
    60
}
fn default_idle_pause_secs() -> u64 {
    600
}
fn default_low_battery_threshold() -> u8 {
    20
}
fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            display_mode: DisplayMode::SingleAggregate,
            pinned_device_id: None,
            poll_interval_secs: default_poll_interval_secs(),
            idle_pause_secs: default_idle_pause_secs(),
            low_battery_threshold: default_low_battery_threshold(),
            icon_style: IconStyle::Number,
            taskbar_bar_enabled: true,
            taskbar_show_all: true,
            taskbar_offset_x: 0,
            enable_ble_gatt: false,
            aliases: BTreeMap::new(),
            category_overrides: BTreeMap::new(),
            hidden_devices: Vec::new(),
            custom_hid_rules: Vec::new(),
        }
    }
}

pub struct ConfigManager {
    config_path: PathBuf,
}

impl ConfigManager {
    pub fn new() -> Self {
        let mut dir = get_roaming_appdata_dir().unwrap_or_else(|| PathBuf::from("."));
        dir.push("PowerDeck");
        dir.push("config.json");
        Self { config_path: dir }
    }

    pub fn load(&self) -> AppConfig {
        let Ok(raw) = fs::read_to_string(&self.config_path) else {
            return AppConfig::default();
        };
        match serde_json::from_str::<AppConfig>(&raw) {
            Ok(mut cfg) => {
                if cfg.poll_interval_secs < 10 {
                    cfg.poll_interval_secs = 10;
                }
                if cfg.idle_pause_secs < 60 {
                    cfg.idle_pause_secs = 60;
                }
                cfg
            }
            Err(_) => {
                // Backup corrupt file before falling back to defaults.
                let bak = self.config_path.with_extension("json.bak");
                let _ = fs::copy(&self.config_path, &bak);
                AppConfig::default()
            }
        }
    }

    pub fn save(&self, cfg: &AppConfig) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(cfg)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write_file(&self.config_path, &json)
    }

    pub fn autostart_enabled(&self) -> bool {
        is_autostart_enabled()
    }

    pub fn set_autostart(&self, enabled: bool) -> Result<(), String> {
        set_autostart(enabled)
    }
}
