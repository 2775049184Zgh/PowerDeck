use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, GetCursorPos, SetForegroundWindow, TrackPopupMenuEx,
    MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

use crate::core::events::UiCommand;
use crate::core::model::{AppSnapshot, DeviceId, DisplayMode, IconStyle};
use crate::win32::raii::{to_wide_null, OwnedMenu};
use crate::win32::theme_dpi::{set_preferred_menu_theme, ThemeInfo};

const IDM_REFRESH: u32 = 1001;
const IDM_MODE_SINGLE: u32 = 1002;
const IDM_MODE_MULTI: u32 = 1003;
const IDM_STYLE_NUMBER: u32 = 1004;
const IDM_STYLE_BAR: u32 = 1005;
const IDM_PROBE_WIZARD: u32 = 1006;
const IDM_AUTOSTART: u32 = 1007;
const IDM_EXIT: u32 = 1008;
const IDM_TASKBAR_SETTINGS: u32 = 1009;
const IDM_BAR_TOGGLE: u32 = 1040;
const IDM_BAR_SHOW_ALL: u32 = 1041;
const IDM_BAR_SHOW_ONE: u32 = 1042;
const IDM_BAR_RESET_POS: u32 = 1043;
const IDM_BLE_GATT: u32 = 1044;

const IDM_THRESH_10: u32 = 1010;
const IDM_THRESH_15: u32 = 1015;
const IDM_THRESH_20: u32 = 1020;
const IDM_THRESH_30: u32 = 1030;
const IDM_THRESH_OFF: u32 = 1000;

const IDM_UNPIN_DEVICE: u32 = 1099;
const IDM_TOGGLE_DEV_BASE: u32 = 2000;
const IDM_PIN_DEV_BASE: u32 = 3000;

pub enum ContextMenuAction {
    Command(UiCommand),
    OpenProbeWizard,
    OpenTaskbarSettings,
}

/// Displays the native Win32 tray right-click menu and returns the selected action.
pub fn show_tray_context_menu(
    hwnd: HWND,
    snapshot: &AppSnapshot,
    theme: ThemeInfo,
) -> Option<ContextMenuAction> {
    set_preferred_menu_theme(!theme.apps_use_light_theme);

    let menu = OwnedMenu::from_raw(unsafe { CreatePopupMenu().ok()? })?;

    append_item(&menu, IDM_REFRESH, "立即刷新电量", false, false);
    append_separator(&menu);

    // Taskbar Embedded Status Bar submenu
    let bar_menu = OwnedMenu::from_raw(unsafe { CreatePopupMenu().ok()? })?;
    append_item(
        &bar_menu,
        IDM_BAR_TOGGLE,
        "显示任务栏常驻状态条",
        snapshot.taskbar_bar_enabled,
        false,
    );
    append_separator(&bar_menu);
    append_item(
        &bar_menu,
        IDM_BAR_SHOW_ALL,
        "上下两行并排显示（最多6台）",
        snapshot.taskbar_show_all,
        !snapshot.taskbar_bar_enabled,
    );
    append_item(
        &bar_menu,
        IDM_BAR_SHOW_ONE,
        "仅显示主设备 / 最低电量",
        !snapshot.taskbar_show_all,
        !snapshot.taskbar_bar_enabled,
    );
    append_separator(&bar_menu);
    append_item(
        &bar_menu,
        IDM_BAR_RESET_POS,
        "重置状态条水平位置",
        false,
        !snapshot.taskbar_bar_enabled,
    );
    append_submenu(&menu, bar_menu, "任务栏常驻状态条");

    // Display Mode submenu
    let mode_menu = OwnedMenu::from_raw(unsafe { CreatePopupMenu().ok()? })?;
    append_item(
        &mode_menu,
        IDM_MODE_SINGLE,
        "聚合单图标（默认）",
        snapshot.display_mode == DisplayMode::SingleAggregate,
        false,
    );
    append_item(
        &mode_menu,
        IDM_MODE_MULTI,
        "设备独立图标",
        snapshot.display_mode == DisplayMode::MultiIndependent,
        false,
    );
    append_separator(&mode_menu);
    append_item(
        &mode_menu,
        IDM_STYLE_NUMBER,
        "图标样式：数字百分比",
        snapshot.icon_style == IconStyle::Number,
        false,
    );
    append_item(
        &mode_menu,
        IDM_STYLE_BAR,
        "图标样式：电池进度条",
        snapshot.icon_style == IconStyle::BatteryBar,
        false,
    );
    append_submenu(&menu, mode_menu, "显示模式切换");

    // Device Management submenu (show/hide + pin primary)
    let dev_menu = OwnedMenu::from_raw(unsafe { CreatePopupMenu().ok()? })?;
    let mut device_index_map: Vec<DeviceId> = Vec::new();
    if snapshot.devices.is_empty() {
        append_item(&dev_menu, 0, "暂无已识别无线设备", false, true);
    } else {
        for (i, dev) in snapshot.devices.iter().enumerate().take(64) {
            let is_visible = !snapshot.hidden_devices.contains(&dev.id);
            let pct = dev
                .level
                .map(|l| format!(" ({l}%)"))
                .unwrap_or_default();
            let label = format!("{}{}", dev.display_name(), pct);
            append_item(
                &dev_menu,
                IDM_TOGGLE_DEV_BASE + i as u32,
                &label,
                is_visible,
                false,
            );
            device_index_map.push(dev.id.clone());
        }

        append_separator(&dev_menu);
        let pin_menu = OwnedMenu::from_raw(unsafe { CreatePopupMenu().ok()? })?;
        append_item(
            &pin_menu,
            IDM_UNPIN_DEVICE,
            "自动（显示电量最低设备）",
            snapshot.pinned_device_id.is_none(),
            false,
        );
        for (i, dev) in snapshot.devices.iter().enumerate().take(64) {
            if snapshot.hidden_devices.contains(&dev.id) {
                continue;
            }
            let is_pinned = snapshot.pinned_device_id.as_ref() == Some(&dev.id);
            append_item(
                &pin_menu,
                IDM_PIN_DEV_BASE + i as u32,
                dev.display_name(),
                is_pinned,
                false,
            );
        }
        append_submenu(&dev_menu, pin_menu, "固定主显示设备");
    }
    append_submenu(&menu, dev_menu, "设备管理");

    append_item(&menu, IDM_PROBE_WIZARD, "添加未知 2.4G 设备...", false, false);

    // Low Battery Threshold submenu
    let thresh_menu = OwnedMenu::from_raw(unsafe { CreatePopupMenu().ok()? })?;
    for (cmd_id, val, label) in [
        (IDM_THRESH_10, 10u8, "10%"),
        (IDM_THRESH_15, 15u8, "15%"),
        (IDM_THRESH_20, 20u8, "20%（默认）"),
        (IDM_THRESH_30, 30u8, "30%"),
        (IDM_THRESH_OFF, 0u8, "关闭提醒"),
    ] {
        append_item(
            &thresh_menu,
            cmd_id,
            label,
            snapshot.low_battery_threshold == val,
            false,
        );
    }
    append_submenu(&menu, thresh_menu, "低电量提醒阈值");

    append_item(&menu, IDM_AUTOSTART, "开机自动启动", snapshot.autostart, false);
    append_item(
        &menu,
        IDM_BLE_GATT,
        "兼容模式：WinRT BLE GATT（重启生效）",
        snapshot.enable_ble_gatt,
        false,
    );
    append_item(
        &menu,
        IDM_TASKBAR_SETTINGS,
        "打开任务栏托盘图标设置...",
        false,
        false,
    );
    append_separator(&menu);
    append_item(&menu, IDM_EXIT, "退出 PowerDeck", false, false);

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
    }

    let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN).0;
    let cmd = unsafe { TrackPopupMenuEx(menu.raw(), flags, pt.x, pt.y, hwnd, None) };
    let selected = cmd.0 as u32;
    if selected == 0 {
        return None;
    }

    match selected {
        IDM_REFRESH => Some(ContextMenuAction::Command(UiCommand::RefreshNow)),
        IDM_BAR_TOGGLE => Some(ContextMenuAction::Command(
            UiCommand::SetTaskbarBarEnabled(!snapshot.taskbar_bar_enabled),
        )),
        IDM_BAR_SHOW_ALL => Some(ContextMenuAction::Command(UiCommand::SetTaskbarShowAll(
            true,
        ))),
        IDM_BAR_SHOW_ONE => Some(ContextMenuAction::Command(UiCommand::SetTaskbarShowAll(
            false,
        ))),
        IDM_BAR_RESET_POS => Some(ContextMenuAction::Command(UiCommand::SetTaskbarOffsetX(0))),
        IDM_MODE_SINGLE => Some(ContextMenuAction::Command(UiCommand::SetDisplayMode(
            DisplayMode::SingleAggregate,
        ))),
        IDM_MODE_MULTI => Some(ContextMenuAction::Command(UiCommand::SetDisplayMode(
            DisplayMode::MultiIndependent,
        ))),
        IDM_STYLE_NUMBER => Some(ContextMenuAction::Command(UiCommand::SetIconStyle(
            IconStyle::Number,
        ))),
        IDM_STYLE_BAR => Some(ContextMenuAction::Command(UiCommand::SetIconStyle(
            IconStyle::BatteryBar,
        ))),
        IDM_PROBE_WIZARD => Some(ContextMenuAction::OpenProbeWizard),
        IDM_THRESH_10 => Some(ContextMenuAction::Command(
            UiCommand::SetLowBatteryThreshold(10),
        )),
        IDM_THRESH_15 => Some(ContextMenuAction::Command(
            UiCommand::SetLowBatteryThreshold(15),
        )),
        IDM_THRESH_20 => Some(ContextMenuAction::Command(
            UiCommand::SetLowBatteryThreshold(20),
        )),
        IDM_THRESH_30 => Some(ContextMenuAction::Command(
            UiCommand::SetLowBatteryThreshold(30),
        )),
        IDM_THRESH_OFF => Some(ContextMenuAction::Command(
            UiCommand::SetLowBatteryThreshold(0),
        )),
        IDM_AUTOSTART => Some(ContextMenuAction::Command(UiCommand::SetAutostart(
            !snapshot.autostart,
        ))),
        IDM_BLE_GATT => Some(ContextMenuAction::Command(UiCommand::SetBleGattEnabled(
            !snapshot.enable_ble_gatt,
        ))),
        IDM_TASKBAR_SETTINGS => Some(ContextMenuAction::OpenTaskbarSettings),
        IDM_EXIT => Some(ContextMenuAction::Command(UiCommand::Shutdown)),
        IDM_UNPIN_DEVICE => Some(ContextMenuAction::Command(UiCommand::SetPinnedDevice(None))),
        id if (IDM_TOGGLE_DEV_BASE..IDM_PIN_DEV_BASE).contains(&id) => {
            let idx = (id - IDM_TOGGLE_DEV_BASE) as usize;
            let dev_id = device_index_map.get(idx)?.clone();
            let currently_hidden = snapshot.hidden_devices.contains(&dev_id);
            Some(ContextMenuAction::Command(UiCommand::SetDeviceHidden {
                id: dev_id,
                hidden: !currently_hidden,
            }))
        }
        id if id >= IDM_PIN_DEV_BASE => {
            let idx = (id - IDM_PIN_DEV_BASE) as usize;
            let dev_id = device_index_map.get(idx)?.clone();
            Some(ContextMenuAction::Command(UiCommand::SetPinnedDevice(Some(
                dev_id,
            ))))
        }
        _ => None,
    }
}

fn append_item(menu: &OwnedMenu, id: u32, text: &str, checked: bool, disabled: bool) {
    let wide = to_wide_null(text);
    let mut flags = MF_STRING;
    if checked {
        flags |= MF_CHECKED;
    } else {
        flags |= MF_UNCHECKED;
    }
    if disabled {
        flags |= MF_GRAYED;
    }
    unsafe {
        let _ = AppendMenuW(menu.raw(), flags, id as usize, PCWSTR(wide.as_ptr()));
    }
}

fn append_separator(menu: &OwnedMenu) {
    unsafe {
        let _ = AppendMenuW(menu.raw(), MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn append_submenu(parent: &OwnedMenu, child: OwnedMenu, text: &str) {
    let wide = to_wide_null(text);
    let raw_child = child.into_raw();
    unsafe {
        let _ = AppendMenuW(
            parent.raw(),
            MF_POPUP,
            raw_child.0 as usize,
            PCWSTR(wide.as_ptr()),
        );
    }
}
