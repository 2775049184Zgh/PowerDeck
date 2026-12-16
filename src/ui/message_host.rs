use crossbeam_channel::Sender;
use std::mem::size_of;
use std::sync::{Arc, Mutex};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{ShellExecuteW, NIN_SELECT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW,
    TranslateMessage, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, GWLP_USERDATA, MSG,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, SW_SHOWNORMAL, WINDOW_EX_STYLE,
    WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_DEVICECHANGE, WM_DPICHANGED, WM_POWERBROADCAST,
    WM_SETTINGCHANGE, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_OVERLAPPED, WTS_SESSION_LOCK,
    WTS_SESSION_UNLOCK,
};

const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

use crate::core::events::{SystemEvent, UiCommand};
use crate::core::model::AppSnapshot;
use crate::ui::context_menu::{show_tray_context_menu, ContextMenuAction};
use crate::ui::flyout_window::FlyoutWindow;
use crate::ui::icon_renderer::IconRenderer;
use crate::ui::probe_wizard::ProbeWizardWindow;
use crate::ui::taskbar_widget::TaskbarWidget;
use crate::ui::tray_manager::TrayManager;
use crate::win32::notify::register_taskbar_created_message;
use crate::win32::power_session::{
    register_device_notifications, register_session_notification, trim_process_working_set,
    unregister_session_notification,
};
use crate::win32::raii::{to_wide_null, OwnedDeviceNotify};
use crate::win32::theme_dpi::{get_window_dpi, query_theme_info, ThemeInfo};

pub const MESSAGE_HOST_CLASS: &str = "PowerDeck_MessageHost_Class";

pub const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 1;
pub const WM_APP_STATE_UPDATED: u32 = WM_APP + 2;
pub const WM_APP_SHOW_FLYOUT: u32 = WM_APP + 3;
pub const WM_APP_BAR_CLICKED: u32 = WM_APP + 4;
pub const WM_APP_BAR_CONTEXTMENU: u32 = WM_APP + 5;

/// Sends a wake-up message to an already running PowerDeck instance to display its Flyout.
pub fn notify_existing_instance() {
    let class = to_wide_null(MESSAGE_HOST_CLASS);
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) } {
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_SHOW_FLYOUT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct HostState {
    renderer: IconRenderer,
    tray: TrayManager,
    taskbar_bar: TaskbarWidget,
    flyout: FlyoutWindow,
    wizard: ProbeWizardWindow,
    ui_cmd_tx: Sender<UiCommand>,
    sys_evt_tx: Sender<SystemEvent>,
    shared_snapshot: Arc<Mutex<Arc<AppSnapshot>>>,
    theme: ThemeInfo,
    dpi: u32,
    taskbar_created_msg: u32,
    _device_notifies: Vec<OwnedDeviceNotify>,
}

/// Thread-safe handle for background threads to notify the Win32 UI message loop.
#[derive(Clone, Copy)]
pub struct HostNotifier(isize);

impl HostNotifier {
    pub fn notify_state_updated(&self) {
        let hwnd = HWND(self.0 as *mut _);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_STATE_UPDATED, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub struct MessageHost {
    hwnd: HWND,
}

impl MessageHost {
    pub fn create() -> windows::core::Result<Self> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let class_name = to_wide_null(MESSAGE_HOST_CLASS);

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }

        // Hidden top-level window (NOT HWND_MESSAGE) so it receives TaskbarCreated & WM_SETTINGCHANGE.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                w!("PowerDeck Host"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                hinstance,
                None,
            )?
        };

        Ok(Self { hwnd })
    }

    pub fn notifier(&self) -> HostNotifier {
        HostNotifier(self.hwnd.0 as isize)
    }

    pub fn run(
        self,
        ui_cmd_tx: Sender<UiCommand>,
        sys_evt_tx: Sender<SystemEvent>,
        shared_snapshot: Arc<Mutex<Arc<AppSnapshot>>>,
    ) -> windows::core::Result<()> {
        let renderer = IconRenderer::new()?;
        let flyout = FlyoutWindow::create(
            renderer.d2d_factory().clone(),
            renderer.dwrite_factory().clone(),
            ui_cmd_tx.clone(),
        )?;
        let taskbar_bar = TaskbarWidget::create(
            self.hwnd,
            WM_APP_BAR_CLICKED,
            WM_APP_BAR_CONTEXTMENU,
            renderer.d2d_factory().clone(),
            renderer.dwrite_factory().clone(),
            renderer.wic_factory().clone(),
            ui_cmd_tx.clone(),
        )?;
        let tray = TrayManager::new(self.hwnd, WM_APP_TRAY_CALLBACK);
        let theme = query_theme_info();
        let dpi = get_window_dpi(self.hwnd);
        let taskbar_created_msg = register_taskbar_created_message();

        register_session_notification(self.hwnd);
        let device_notifies = register_device_notifications(self.hwnd);

        let mut state = Box::new(HostState {
            renderer,
            tray,
            taskbar_bar,
            flyout,
            wizard: ProbeWizardWindow::new(),
            ui_cmd_tx,
            sys_evt_tx,
            shared_snapshot,
            theme,
            dpi,
            taskbar_created_msg,
            _device_notifies: device_notifies,
        });

        // Perform initial tray render immediately, then trim startup working set.
        sync_ui(&mut state);
        trim_process_working_set();

        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        Ok(())
    }
}

fn read_snapshot(shared: &Arc<Mutex<Arc<AppSnapshot>>>) -> Option<Arc<AppSnapshot>> {
    shared.lock().ok().map(|guard| Arc::clone(&guard))
}

fn sync_ui(st: &mut HostState) {
    if let Some(snap) = read_snapshot(&st.shared_snapshot) {
        st.tray.sync(&st.renderer, &snap, st.dpi, st.theme);
        st.taskbar_bar.update(Arc::clone(&snap), st.theme);
        st.flyout.update_data(snap, st.theme);
    }
}

fn dispatch_context_menu(hwnd: HWND, st: &mut HostState) {
    st.flyout.hide();
    if let Some(snap) = read_snapshot(&st.shared_snapshot) {
        if let Some(action) = show_tray_context_menu(hwnd, &snap, st.theme) {
            match action {
                ContextMenuAction::OpenProbeWizard => {
                    st.wizard.open(st.ui_cmd_tx.clone(), st.theme);
                }
                ContextMenuAction::OpenTaskbarSettings => unsafe {
                    let _ = ShellExecuteW(
                        hwnd,
                        w!("open"),
                        w!("ms-settings:taskbar"),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                },
                ContextMenuAction::Command(UiCommand::Shutdown) => {
                    let _ = st.ui_cmd_tx.send(UiCommand::Shutdown);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ContextMenuAction::Command(cmd) => {
                    let _ = st.ui_cmd_tx.send(cmd);
                }
            }
        }
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    if msg == st.taskbar_created_msg && st.taskbar_created_msg != 0 {
        crate::log_info!("TaskbarCreated received; recreating tray icons");
        st.tray.on_taskbar_created();
        sync_ui(st);
        return LRESULT(0);
    }

    match msg {
        WM_APP_STATE_UPDATED => {
            sync_ui(st);
            LRESULT(0)
        }
        WM_APP_SHOW_FLYOUT => {
            if let Some(snap) = read_snapshot(&st.shared_snapshot) {
                let rect = st.taskbar_bar.get_rect().or_else(|| st.tray.get_icon_rect(1));
                st.flyout.show_at(rect, snap, st.theme);
            }
            LRESULT(0)
        }
        WM_APP_BAR_CLICKED => {
            if let Some(snap) = read_snapshot(&st.shared_snapshot) {
                let rect = st.taskbar_bar.get_rect();
                st.flyout.toggle_at(rect, snap, st.theme);
            }
            LRESULT(0)
        }
        WM_APP_BAR_CONTEXTMENU => {
            dispatch_context_menu(hwnd, st);
            LRESULT(0)
        }
        WM_APP_TRAY_CALLBACK => {
            // NOTIFYICON_VERSION_4 packs event in LOWORD(lParam) and icon ID in HIWORD(lParam).
            // Only handle NIN_SELECT/NIN_KEYSELECT for left-click and WM_CONTEXTMENU for right-click
            // (do NOT also handle WM_LBUTTONUP/WM_RBUTTONUP, otherwise v4 fires twice and flickers).
            let event = (lparam.0 & 0xFFFF) as u32;
            let icon_id = ((lparam.0 >> 16) & 0xFFFF) as u32;

            if event == NIN_SELECT || event == NIN_KEYSELECT {
                if let Some(snap) = read_snapshot(&st.shared_snapshot) {
                    let rect = st.tray.get_icon_rect(icon_id);
                    st.flyout.toggle_at(rect, snap, st.theme);
                }
            } else if event == WM_CONTEXTMENU {
                dispatch_context_menu(hwnd, st);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let new_theme = query_theme_info();
            if new_theme != st.theme {
                st.theme = new_theme;
                sync_ui(st);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi >= 96 && new_dpi != st.dpi {
                st.dpi = new_dpi;
                sync_ui(st);
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            match wparam.0 as u32 {
                PBT_APMSUSPEND => {
                    let _ = st.sys_evt_tx.send(SystemEvent::PowerSuspend);
                }
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    let _ = st.sys_evt_tx.send(SystemEvent::PowerResume);
                }
                _ => {}
            }
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE => {
            match wparam.0 as u32 {
                WTS_SESSION_LOCK => {
                    let _ = st.sys_evt_tx.send(SystemEvent::SessionLocked);
                }
                WTS_SESSION_UNLOCK => {
                    let _ = st.sys_evt_tx.send(SystemEvent::SessionUnlocked);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            let evt = wparam.0 as u32;
            if evt == DBT_DEVICEARRIVAL || evt == DBT_DEVICEREMOVECOMPLETE {
                let _ = st.sys_evt_tx.send(SystemEvent::DeviceArrivalOrRemoval);
            }
            LRESULT(1)
        }
        WM_DESTROY => {
            unregister_session_notification(hwnd);
            st.wizard.close();
            st.flyout.destroy();
            st.taskbar_bar.destroy();
            st.tray.remove_all();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
