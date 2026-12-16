use crossbeam_channel::{select, Receiver, Sender};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::config::{AppConfig, ConfigManager};
use crate::core::events::{DeviceReading, ProviderEvent, SystemEvent, UiCommand};
use crate::core::model::{
    AppSnapshot, ChargingState, DeviceId, DeviceInfo, LowBatteryNotification,
};
use crate::providers::custom_hid::CustomHidRuleProvider;
use crate::providers::BatteryProvider;
use crate::win32::power_session::idle_duration_secs;

/// Pure testable state machine implementing device aggregation, sleep retention,
/// low-battery +5% hysteresis debounce, and configuration mutations.
pub struct BatteryManagerState {
    devices: BTreeMap<DeviceId, DeviceInfo>,
    low_battery_notified: HashMap<DeviceId, bool>,
    pending_notifications: Vec<LowBatteryNotification>,
    pub config: AppConfig,
    pub autostart: bool,
    pub is_locked: bool,
    pub is_suspended: bool,
}

impl BatteryManagerState {
    pub fn new(config: AppConfig, autostart: bool) -> Self {
        Self {
            devices: BTreeMap::new(),
            low_battery_notified: HashMap::new(),
            pending_notifications: Vec::new(),
            config,
            autostart,
            is_locked: false,
            is_suspended: false,
        }
    }

    pub fn should_poll(&self, user_idle_secs: u64) -> bool {
        !self.is_locked && !self.is_suspended && user_idle_secs < self.config.idle_pause_secs
    }

    pub fn apply_provider_event(&mut self, event: ProviderEvent) {
        match event {
            ProviderEvent::Reading(reading) => self.apply_reading(reading),
            ProviderEvent::MarkSleeping { id } => {
                if let Some(dev) = self.devices.get_mut(&id) {
                    // Sleep retention: NEVER reset level to 0 or remove the device.
                    dev.is_sleeping = true;
                }
            }
            ProviderEvent::MarkDisconnected { id } => {
                if let Some(dev) = self.devices.get_mut(&id) {
                    dev.is_connected = false;
                    dev.is_sleeping = false;
                }
            }
        }
    }

    fn apply_reading(&mut self, reading: DeviceReading) {
        let alias = self.config.aliases.get(reading.id.as_str()).cloned();
        let category_override = self
            .config
            .category_overrides
            .get(reading.id.as_str())
            .copied();
        let entry = self
            .devices
            .entry(reading.id.clone())
            .or_insert_with(|| DeviceInfo {
                id: reading.id.clone(),
                name: reading.name.clone(),
                alias: alias.clone(),
                level: reading.level,
                charging: reading.charging,
                is_connected: reading.is_connected,
                is_sleeping: reading.is_sleeping,
                protocol: reading.protocol,
                detected_category: reading.category,
                category_override,
                last_updated: reading.timestamp,
            });

        if !reading.name.is_empty() {
            entry.name = reading.name;
        }
        entry.alias = alias;
        entry.category_override = category_override;
        if let Some(cat) = reading.category {
            if cat != crate::core::model::DeviceCategory::Generic
                || entry.detected_category.is_none()
            {
                entry.detected_category = Some(cat);
            }
        }
        entry.protocol = reading.protocol;
        entry.is_connected = reading.is_connected;
        entry.is_sleeping = reading.is_sleeping;
        if reading.charging != ChargingState::Unknown || entry.charging == ChargingState::Unknown {
            entry.charging = reading.charging;
        }
        if let Some(lvl) = reading.level {
            entry.level = Some(lvl.min(100));
            entry.last_updated = reading.timestamp;
        }

        self.evaluate_low_battery(&reading.id);
    }

    fn evaluate_low_battery(&mut self, id: &DeviceId) {
        let threshold = self.config.low_battery_threshold;
        if threshold == 0 {
            return;
        }
        let Some(dev) = self.devices.get(id) else {
            return;
        };
        let Some(level) = dev.level else {
            return;
        };
        if self.config.hidden_devices.contains(id) {
            return;
        }

        let notified = self.low_battery_notified.entry(id.clone()).or_insert(false);

        if level <= threshold && dev.charging == ChargingState::Discharging && !*notified {
            *notified = true;
            self.pending_notifications.push(LowBatteryNotification {
                device_id: id.clone(),
                device_name: dev.display_name().to_string(),
                level,
            });
        } else if level >= threshold.saturating_add(5) {
            // Reset hysteresis flag only when battery recovers by at least +5%.
            *notified = false;
        }
    }

    pub fn apply_ui_command(&mut self, cmd: UiCommand) -> (bool, bool) {
        // Returns (config_dirty, trigger_refresh)
        match cmd {
            UiCommand::RefreshNow => (false, true),
            UiCommand::SetDisplayMode(mode) => {
                self.config.display_mode = mode;
                (true, false)
            }
            UiCommand::SetIconStyle(style) => {
                self.config.icon_style = style;
                (true, false)
            }
            UiCommand::SetPinnedDevice(id) => {
                self.config.pinned_device_id = id;
                (true, false)
            }
            UiCommand::SetDeviceHidden { id, hidden } => {
                if hidden {
                    if !self.config.hidden_devices.contains(&id) {
                        self.config.hidden_devices.push(id.clone());
                    }
                    if self.config.pinned_device_id.as_ref() == Some(&id) {
                        self.config.pinned_device_id = None;
                    }
                } else {
                    self.config.hidden_devices.retain(|x| x != &id);
                }
                (true, false)
            }
            UiCommand::RenameDevice { id, alias } => {
                let clean = alias
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                match clean {
                    Some(name) => {
                        self.config.aliases.insert(id.0.clone(), name.clone());
                        if let Some(dev) = self.devices.get_mut(&id) {
                            dev.alias = Some(name);
                        }
                    }
                    None => {
                        self.config.aliases.remove(&id.0);
                        if let Some(dev) = self.devices.get_mut(&id) {
                            dev.alias = None;
                        }
                    }
                }
                (true, false)
            }
            UiCommand::SetDeviceCategory { id, category } => {
                match category {
                    Some(cat) => {
                        self.config.category_overrides.insert(id.0.clone(), cat);
                        if let Some(dev) = self.devices.get_mut(&id) {
                            dev.category_override = Some(cat);
                        }
                    }
                    None => {
                        self.config.category_overrides.remove(&id.0);
                        if let Some(dev) = self.devices.get_mut(&id) {
                            dev.category_override = None;
                        }
                    }
                }
                (true, false)
            }
            UiCommand::SetLowBatteryThreshold(threshold) => {
                self.config.low_battery_threshold = threshold;
                self.low_battery_notified.clear();
                (true, false)
            }
            UiCommand::SetAutostart(enabled) => {
                self.autostart = enabled;
                (false, false)
            }
            UiCommand::SetTaskbarBarEnabled(enabled) => {
                self.config.taskbar_bar_enabled = enabled;
                (true, false)
            }
            UiCommand::SetTaskbarShowAll(show_all) => {
                self.config.taskbar_show_all = show_all;
                (true, false)
            }
            UiCommand::SetTaskbarOffsetX(offset_x) => {
                self.config.taskbar_offset_x = offset_x;
                (true, false)
            }
            UiCommand::SetBleGattEnabled(enabled) => {
                self.config.enable_ble_gatt = enabled;
                (true, false)
            }
            UiCommand::AddCustomHidRule(rule) => {
                self.config
                    .custom_hid_rules
                    .retain(|r| r.device_id() != rule.device_id());
                self.config.custom_hid_rules.push(rule);
                (true, true)
            }
            UiCommand::Shutdown => (false, false),
        }
    }

    pub fn build_snapshot(&mut self) -> AppSnapshot {
        let mut devices: Vec<DeviceInfo> = self.devices.values().cloned().collect();
        devices.sort_by(|a, b| {
            b.is_connected
                .cmp(&a.is_connected)
                .then_with(|| a.is_sleeping.cmp(&b.is_sleeping))
                .then_with(|| a.display_name().cmp(b.display_name()))
        });
        let pending_notifications = std::mem::take(&mut self.pending_notifications);
        AppSnapshot {
            devices,
            hidden_devices: self.config.hidden_devices.clone(),
            display_mode: self.config.display_mode,
            icon_style: self.config.icon_style,
            pinned_device_id: self.config.pinned_device_id.clone(),
            low_battery_threshold: self.config.low_battery_threshold,
            autostart: self.autostart,
            taskbar_bar_enabled: self.config.taskbar_bar_enabled,
            taskbar_show_all: self.config.taskbar_show_all,
            taskbar_offset_x: self.config.taskbar_offset_x,
            enable_ble_gatt: self.config.enable_ble_gatt,
            pending_notifications,
        }
    }
}

pub struct ManagerChannels {
    pub ui_cmd_tx: Sender<UiCommand>,
    pub sys_evt_tx: Sender<SystemEvent>,
    pub snapshot: Arc<Mutex<Arc<AppSnapshot>>>,
}

/// Spawns the Manager thread and all registered providers.
pub fn spawn_manager(
    config_mgr: ConfigManager,
    mut providers: Vec<Box<dyn BatteryProvider>>,
    custom_provider: Arc<Mutex<CustomHidRuleProvider>>,
    shutdown: Arc<AtomicBool>,
    notify_ui: Box<dyn Fn() + Send + 'static>,
) -> (ManagerChannels, thread::JoinHandle<()>) {
    let config = config_mgr.load();
    let autostart = config_mgr.autostart_enabled();

    if let Ok(mut guard) = custom_provider.lock() {
        guard.update_rules(config.custom_hid_rules.clone());
    }

    let mut state = BatteryManagerState::new(config, autostart);
    let initial_snapshot = Arc::new(state.build_snapshot());
    let shared_snapshot = Arc::new(Mutex::new(initial_snapshot));

    let (provider_tx, provider_rx) = crossbeam_channel::unbounded::<ProviderEvent>();
    let (ui_cmd_tx, ui_cmd_rx) = crossbeam_channel::unbounded::<UiCommand>();
    let (sys_evt_tx, sys_evt_rx) = crossbeam_channel::unbounded::<SystemEvent>();

    let snapshot_for_thread = Arc::clone(&shared_snapshot);

    let handle = thread::Builder::new()
        .name("powerdeck-manager".into())
        .spawn(move || {
            // Start all providers' long-running listeners safely.
            for provider in &mut providers {
                let p_tx = provider_tx.clone();
                let p_shut = Arc::clone(&shutdown);
                let name = provider.name();
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    provider.start(p_tx, p_shut)
                }));
                match res {
                    Ok(Ok(())) => crate::log_info!("Provider {name} started"),
                    Ok(Err(e)) => crate::log_warn!("Provider {name} failed to start: {e}"),
                    Err(_) => crate::log_warn!("Provider {name} panicked during start"),
                }
            }

            // Initial poll right after startup.
            poll_all(&mut providers, &custom_provider, &provider_tx);
            drain_provider_events(&provider_rx, &mut state);
            publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);

            let mut last_poll = Instant::now();
            let mut pending_hotplug_at: Option<Instant> = None;
            let mut pending_resume_at: Option<Instant> = None;

            while !shutdown.load(Ordering::Relaxed) {
                let tick = Duration::from_millis(250);
                select! {
                    recv(provider_rx) -> msg => {
                        if let Ok(evt) = msg {
                            state.apply_provider_event(evt);
                            drain_provider_events(&provider_rx, &mut state);
                            publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);
                        }
                    }
                    recv(ui_cmd_rx) -> msg => {
                        if let Ok(cmd) = msg {
                            if matches!(cmd, UiCommand::Shutdown) {
                                shutdown.store(true, Ordering::SeqCst);
                                break;
                            }
                            if let UiCommand::SetAutostart(enabled) = cmd {
                                if let Err(e) = config_mgr.set_autostart(enabled) {
                                    crate::log_warn!("set_autostart failed: {e}");
                                }
                                state.autostart = config_mgr.autostart_enabled();
                                publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);
                                continue;
                            }
                            let added_rule = matches!(cmd, UiCommand::AddCustomHidRule(_));
                            let (dirty, refresh) = state.apply_ui_command(cmd);
                            if added_rule {
                                if let Ok(mut guard) = custom_provider.lock() {
                                    guard.update_rules(state.config.custom_hid_rules.clone());
                                }
                            }
                            if dirty {
                                if let Err(e) = config_mgr.save(&state.config) {
                                    crate::log_warn!("config save failed: {e}");
                                }
                            }
                            if refresh {
                                poll_all(&mut providers, &custom_provider, &provider_tx);
                                last_poll = Instant::now();
                                drain_provider_events(&provider_rx, &mut state);
                            }
                            publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);
                        }
                    }
                    recv(sys_evt_rx) -> msg => {
                        if let Ok(evt) = msg {
                            match evt {
                                SystemEvent::SessionLocked => {
                                    state.is_locked = true;
                                }
                                SystemEvent::SessionUnlocked => {
                                    state.is_locked = false;
                                    pending_resume_at = Some(Instant::now() + Duration::from_secs(1));
                                }
                                SystemEvent::PowerSuspend => {
                                    state.is_suspended = true;
                                }
                                SystemEvent::PowerResume => {
                                    state.is_suspended = false;
                                    pending_resume_at = Some(Instant::now() + Duration::from_secs(2));
                                }
                                SystemEvent::DeviceArrivalOrRemoval => {
                                    // 500ms debounce window for rapid composite USB arrivals.
                                    pending_hotplug_at = Some(Instant::now() + Duration::from_millis(500));
                                }
                            }
                        }
                    }
                    default(tick) => {}
                }

                let now = Instant::now();

                if let Some(due) = pending_hotplug_at {
                    if now >= due {
                        pending_hotplug_at = None;
                        on_device_change_all(&mut providers, &custom_provider, &provider_tx);
                        last_poll = now;
                        drain_provider_events(&provider_rx, &mut state);
                        publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);
                    }
                }

                if let Some(due) = pending_resume_at {
                    if now >= due {
                        pending_resume_at = None;
                        poll_all(&mut providers, &custom_provider, &provider_tx);
                        last_poll = now;
                        drain_provider_events(&provider_rx, &mut state);
                        publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);
                    }
                }

                let poll_interval = Duration::from_secs(state.config.poll_interval_secs.max(10));
                if now.duration_since(last_poll) >= poll_interval {
                    last_poll = now;
                    let idle = idle_duration_secs();
                    if state.should_poll(idle) {
                        poll_all(&mut providers, &custom_provider, &provider_tx);
                        drain_provider_events(&provider_rx, &mut state);
                        publish_snapshot(&mut state, &snapshot_for_thread, &notify_ui);
                    } else {
                        crate::log_info!(
                            "Skipping active poll (idle={idle}s, locked={}, suspended={})",
                            state.is_locked,
                            state.is_suspended
                        );
                    }
                }
            }

            // Graceful shutdown for all providers.
            for provider in &mut providers {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    provider.shutdown();
                }));
            }
        })
        .expect("failed to spawn manager thread");

    (
        ManagerChannels {
            ui_cmd_tx,
            sys_evt_tx,
            snapshot: shared_snapshot,
        },
        handle,
    )
}

fn drain_provider_events(rx: &Receiver<ProviderEvent>, state: &mut BatteryManagerState) {
    while let Ok(evt) = rx.try_recv() {
        state.apply_provider_event(evt);
    }
}

fn poll_all(
    providers: &mut [Box<dyn BatteryProvider>],
    custom_provider: &Arc<Mutex<CustomHidRuleProvider>>,
    tx: &Sender<ProviderEvent>,
) {
    for provider in providers {
        let name = provider.name();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider.poll(tx)));
        if let Ok(Err(e)) = res {
            crate::log_warn!("Provider {name} poll error: {e}");
        } else if res.is_err() {
            crate::log_warn!("Provider {name} panicked during poll");
        }
    }
    if let Ok(mut guard) = custom_provider.lock() {
        let _ = guard.poll(tx);
    }
}

fn on_device_change_all(
    providers: &mut [Box<dyn BatteryProvider>],
    custom_provider: &Arc<Mutex<CustomHidRuleProvider>>,
    tx: &Sender<ProviderEvent>,
) {
    for provider in providers {
        let name = provider.name();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            provider.on_device_change(tx)
        }));
        if let Ok(Err(e)) = res {
            crate::log_warn!("Provider {name} hotplug error: {e}");
        }
    }
    if let Ok(mut guard) = custom_provider.lock() {
        let _ = guard.poll(tx);
    }
}

fn publish_snapshot(
    state: &mut BatteryManagerState,
    shared: &Arc<Mutex<Arc<AppSnapshot>>>,
    notify_ui: &dyn Fn(),
) {
    let snap = Arc::new(state.build_snapshot());
    if let Ok(mut slot) = shared.lock() {
        *slot = snap;
    }
    notify_ui();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::DeviceProtocol;
    use std::time::SystemTime;

    fn make_reading(id: &str, level: u8, charging: ChargingState) -> ProviderEvent {
        ProviderEvent::Reading(DeviceReading {
            id: DeviceId::new(id),
            name: "Test Mouse".into(),
            level: Some(level),
            charging,
            is_connected: true,
            is_sleeping: false,
            protocol: DeviceProtocol::Hid24G,
            category: None,
            timestamp: SystemTime::now(),
        })
    }

    #[test]
    fn sleep_retention_keeps_last_known_level() {
        let mut mgr = BatteryManagerState::new(AppConfig::default(), false);
        mgr.apply_provider_event(make_reading("m1", 67, ChargingState::Discharging));
        mgr.apply_provider_event(ProviderEvent::MarkSleeping {
            id: DeviceId::new("m1"),
        });

        let snap = mgr.build_snapshot();
        assert_eq!(snap.devices.len(), 1);
        assert_eq!(snap.devices[0].level, Some(67));
        assert!(snap.devices[0].is_sleeping);
    }

    #[test]
    fn low_battery_hysteresis_requires_plus_five_percent_recovery() {
        let mut cfg = AppConfig::default();
        cfg.low_battery_threshold = 20;
        let mut mgr = BatteryManagerState::new(cfg, false);

        // Drops to 20% -> notifies once
        mgr.apply_provider_event(make_reading("m1", 20, ChargingState::Discharging));
        let snap1 = mgr.build_snapshot();
        assert_eq!(snap1.pending_notifications.len(), 1);

        // Fluctuates 21% -> 19% -> must NOT notify again (did not reach 25%)
        mgr.apply_provider_event(make_reading("m1", 21, ChargingState::Discharging));
        mgr.apply_provider_event(make_reading("m1", 19, ChargingState::Discharging));
        let snap2 = mgr.build_snapshot();
        assert_eq!(snap2.pending_notifications.len(), 0);

        // Recovers to 25% -> resets flag, then drops to 20% -> notifies again
        mgr.apply_provider_event(make_reading("m1", 25, ChargingState::Charging));
        mgr.apply_provider_event(make_reading("m1", 20, ChargingState::Discharging));
        let snap3 = mgr.build_snapshot();
        assert_eq!(snap3.pending_notifications.len(), 1);
    }

    #[test]
    fn charging_device_does_not_trigger_low_battery_alert() {
        let mut mgr = BatteryManagerState::new(AppConfig::default(), false);
        mgr.apply_provider_event(make_reading("m1", 10, ChargingState::Charging));
        let snap = mgr.build_snapshot();
        assert!(snap.pending_notifications.is_empty());
    }

    #[test]
    fn idle_guard_blocks_poll_when_locked_suspended_or_idle() {
        let mut mgr = BatteryManagerState::new(AppConfig::default(), false);
        assert!(mgr.should_poll(0));
        assert!(mgr.should_poll(599));
        assert!(!mgr.should_poll(600));

        mgr.is_locked = true;
        assert!(!mgr.should_poll(0));
        mgr.is_locked = false;

        mgr.is_suspended = true;
        assert!(!mgr.should_poll(0));
    }

    #[test]
    fn aggregate_device_prefers_pinned_then_lowest_online() {
        let mut mgr = BatteryManagerState::new(AppConfig::default(), false);
        mgr.apply_provider_event(make_reading("m1", 80, ChargingState::Discharging));
        mgr.apply_provider_event(make_reading("m2", 35, ChargingState::Discharging));

        let snap = mgr.build_snapshot();
        assert_eq!(
            snap.select_aggregate_device().unwrap().id,
            DeviceId::new("m2")
        );

        mgr.apply_ui_command(UiCommand::SetPinnedDevice(Some(DeviceId::new("m1"))));
        let snap2 = mgr.build_snapshot();
        assert_eq!(
            snap2.select_aggregate_device().unwrap().id,
            DeviceId::new("m1")
        );
    }
}
