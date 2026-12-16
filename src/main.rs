#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod providers;
mod ui;
mod win32;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::core::battery_manager::spawn_manager;
use crate::core::config::ConfigManager;
use crate::core::events::UiCommand;
use crate::providers::bluetooth_pnp::BluetoothPnpProvider;
use crate::providers::corsair_hid::CorsairHidProvider;
use crate::providers::custom_hid::CustomHidRuleProvider;
use crate::providers::gamepad::GamepadProvider;
use crate::providers::logitech_hid::LogitechHidProvider;
use crate::providers::rapoo_hid::RapooHidProvider;
use crate::providers::razer_hid::RazerHidProvider;
use crate::providers::standard_hid::StandardHidBatteryProvider;
use crate::providers::steelseries_hid::SteelSeriesHidProvider;
use crate::providers::BatteryProvider;
use crate::ui::message_host::{notify_existing_instance, MessageHost};
use crate::win32::raii::{ComGuard, OwnedMutex};

const SINGLE_INSTANCE_MUTEX: &str = r"Global\PowerDeck_SingleInstance_Mutex";

fn main() {
    let debug_mode = std::env::args().any(|a| a == "--debug");
    core::logging::init(debug_mode);

    // Ensure single instance via global named mutex.
    let _instance_mutex = match OwnedMutex::try_acquire_single_instance(SINGLE_INSTANCE_MUTEX) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            notify_existing_instance();
            return;
        }
        Err(err) => {
            log_warn!("Failed to acquire single-instance mutex: {err}");
            return;
        }
    };

    // Initialize STA COM for Direct2D / DirectWrite / WIC / Shell on UI thread.
    let _com = ComGuard::init_sta();

    let host = match MessageHost::create() {
        Ok(h) => h,
        Err(err) => {
            log_warn!("Failed to create MessageHost window: {err}");
            return;
        }
    };
    let notifier = host.notifier();

    let config_mgr = ConfigManager::new();
    let initial_cfg = config_mgr.load();
    let shutdown = Arc::new(AtomicBool::new(false));
    let custom_provider = Arc::new(Mutex::new(CustomHidRuleProvider::new(Vec::new())));

    let providers: Vec<Box<dyn BatteryProvider>> = vec![
        Box::new(BluetoothPnpProvider::new(initial_cfg.enable_ble_gatt)),
        Box::new(LogitechHidProvider::new()),
        Box::new(RazerHidProvider::new()),
        Box::new(SteelSeriesHidProvider::new()),
        Box::new(CorsairHidProvider::new()),
        Box::new(RapooHidProvider::new()),
        Box::new(GamepadProvider::new()),
        Box::new(StandardHidBatteryProvider::new()),
    ];

    let (channels, manager_handle) = spawn_manager(
        config_mgr,
        providers,
        custom_provider,
        Arc::clone(&shutdown),
        Box::new(move || notifier.notify_state_updated()),
    );

    let cmd_tx_exit = channels.ui_cmd_tx.clone();
    if let Err(err) = host.run(channels.ui_cmd_tx, channels.sys_evt_tx, channels.snapshot) {
        log_warn!("MessageHost loop exited with error: {err}");
    }

    // Ensure clean shutdown of background manager & provider threads.
    shutdown.store(true, Ordering::SeqCst);
    let _ = cmd_tx_exit.send(UiCommand::Shutdown);
    let _ = manager_handle.join();
}
