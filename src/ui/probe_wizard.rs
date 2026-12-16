use crossbeam_channel::{unbounded, Receiver, Sender};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, COLOR_WINDOW, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_QUALITY, FF_SWISS,
    HBRUSH, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, GetWindowTextW, KillTimer,
    LoadCursorW, RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, ES_AUTOHSCROLL, GWLP_USERDATA,
    HMENU, IDC_ARROW, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WM_TIMER,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE, WS_VSCROLL,
};

use crate::core::events::{ProbeCandidate, ProbeEvent, UiCommand};
use crate::providers::custom_hid::start_probe_session;
use crate::win32::raii::{from_wide_slice, to_wide_null, OwnedFont};
use crate::win32::theme_dpi::{apply_window_dark_mode, ThemeInfo};

const WIZARD_CLASS: &str = "PowerDeck_ProbeWizard_Class";
const POLL_TIMER_ID: usize = 7001;

const ID_BTN_START: usize = 6001;
const ID_BTN_SAVE: usize = 6002;
const ID_BTN_CLOSE: usize = 6003;
const ID_LIST_CANDIDATES: usize = 6004;
const ID_EDIT_NAME: usize = 6005;

struct WizardState {
    ui_cmd_tx: Sender<UiCommand>,
    status_hwnd: HWND,
    list_hwnd: HWND,
    name_hwnd: HWND,
    start_btn: HWND,
    save_btn: HWND,
    _font: Option<OwnedFont>,
    probe_rx: Option<Receiver<ProbeEvent>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    probe_thread: Option<thread::JoinHandle<()>>,
    candidates: Vec<ProbeCandidate>,
    running: bool,
}

impl WizardState {
    fn stop_probe(&mut self) {
        if let Some(ref flag) = self.cancel_flag {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(t) = self.probe_thread.take() {
            let _ = t.join();
        }
        self.cancel_flag = None;
        self.probe_rx = None;
        self.running = false;
    }
}

pub struct ProbeWizardWindow {
    hwnd: Option<HWND>,
}

impl ProbeWizardWindow {
    pub fn new() -> Self {
        Self { hwnd: None }
    }

    pub fn open(&mut self, ui_cmd_tx: Sender<UiCommand>, theme: ThemeInfo) {
        if let Some(hwnd) = self.hwnd {
            if unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(hwnd).as_bool() } {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
                return;
            }
            self.hwnd = None;
        }

        let Ok(hinstance) = (unsafe { GetModuleHandleW(None) }) else {
            return;
        };
        let class_name = to_wide_null(WIZARD_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wizard_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                w!("PowerDeck · 未知 2.4G 设备 30 秒协议嗅探向导"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
                220,
                180,
                560,
                410,
                None,
                None,
                hinstance,
                None,
            )
        }) else {
            return;
        };
        apply_window_dark_mode(hwnd, !theme.apps_use_light_theme);

        let font = OwnedFont::from_raw(unsafe {
            CreateFontW(
                -14,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                DEFAULT_QUALITY.0 as u32,
                FF_SWISS.0 as u32,
                w!("Segoe UI"),
            )
        });

        let intro = to_wide_null(
            "步骤：点击“开始 30 秒嗅探”后，请拨动目标无线设备电源开关或插拔充电线，系统将自动过滤出电量特征字节。",
        );
        let status_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(intro.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                16,
                14,
                512,
                42,
                hwnd,
                None,
                hinstance,
                None,
            )
            .unwrap_or_default()
        };

        let list_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("LISTBOX"),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_VSCROLL
                    | WS_TABSTOP
                    | WINDOW_STYLE(LBS_NOTIFY as u32),
                16,
                64,
                512,
                196,
                hwnd,
                HMENU(ID_LIST_CANDIDATES as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };

        let name_label = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("设备名称（保存用）："),
                WS_CHILD | WS_VISIBLE,
                16,
                276,
                145,
                24,
                hwnd,
                None,
                hinstance,
                None,
            )
            .unwrap_or_default()
        };

        let name_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!("自定义 2.4G 设备"),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_TABSTOP
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                164,
                272,
                364,
                26,
                hwnd,
                HMENU(ID_EDIT_NAME as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };

        let start_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("开始 30 秒嗅探"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                16,
                318,
                150,
                32,
                hwnd,
                HMENU(ID_BTN_START as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };

        let save_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("保存选中规则"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                296,
                318,
                126,
                32,
                hwnd,
                HMENU(ID_BTN_SAVE as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        unsafe {
            let _ = EnableWindow(save_btn, false);
        }

        let close_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("关闭"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                432,
                318,
                96,
                32,
                hwnd,
                HMENU(ID_BTN_CLOSE as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };

        if let Some(ref f) = font {
            for ctrl in [
                status_hwnd,
                list_hwnd,
                name_label,
                name_hwnd,
                start_btn,
                save_btn,
                close_btn,
            ] {
                unsafe {
                    let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(f.raw().0 as usize), LPARAM(1));
                }
            }
        }

        let state = Box::new(WizardState {
            ui_cmd_tx,
            status_hwnd,
            list_hwnd,
            name_hwnd,
            start_btn,
            save_btn,
            _font: font,
            probe_rx: None,
            cancel_flag: None,
            probe_thread: None,
            candidates: Vec::new(),
            running: false,
        });

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            let _ = SetForegroundWindow(hwnd);
        }

        self.hwnd = Some(hwnd);
    }

    pub fn close(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            if unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(hwnd).as_bool() } {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

unsafe extern "system" fn wizard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_BTN_START => {
                        if st.running {
                            st.stop_probe();
                            let _ = KillTimer(hwnd, POLL_TIMER_ID);
                            set_text(st.start_btn, "重新开始 30 秒嗅探");
                            set_text(st.status_hwnd, "已停止嗅探。可从下方列表选择候选项保存。");
                        } else {
                            start_sniffing(hwnd, st);
                        }
                        return LRESULT(0);
                    }
                    ID_BTN_SAVE => {
                        save_selected_candidate(hwnd, st);
                        return LRESULT(0);
                    }
                    ID_BTN_CLOSE => {
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
            WM_TIMER => {
                if wparam.0 == POLL_TIMER_ID {
                    poll_probe_events(hwnd, st);
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                let _ = KillTimer(hwnd, POLL_TIMER_ID);
                st.stop_probe();
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn start_sniffing(hwnd: HWND, st: &mut WizardState) {
    st.stop_probe();
    st.candidates.clear();
    refresh_listbox(st);

    let (tx, rx) = unbounded::<ProbeEvent>();
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = start_probe_session(tx, Arc::clone(&cancel));

    st.probe_rx = Some(rx);
    st.cancel_flag = Some(cancel);
    st.probe_thread = Some(handle);
    st.running = true;

    set_text(st.start_btn, "停止嗅探");
    set_text(
        st.status_hwnd,
        "正在嗅探 UsagePage >= 0xFF00 设备... 请拨动设备电源开关或插拔充电线。",
    );
    unsafe {
        let _ = EnableWindow(st.save_btn, false);
        let _ = SetTimer(hwnd, POLL_TIMER_ID, 250, None);
    }
}

fn poll_probe_events(hwnd: HWND, st: &mut WizardState) {
    let mut events = Vec::new();
    if let Some(ref rx) = st.probe_rx {
        while let Ok(evt) = rx.try_recv() {
            events.push(evt);
        }
    }

    for evt in events {
        match evt {
            ProbeEvent::Started { device_count } => {
                set_text(
                    st.status_hwnd,
                    &format!("已发现 {device_count} 个候选 Vendor HID 端点，请操作设备开关/充电线（剩余 30 秒）..."),
                );
            }
            ProbeEvent::Tick {
                remaining_secs,
                candidates,
            } => {
                st.candidates = candidates;
                refresh_listbox(st);
                set_text(
                    st.status_hwnd,
                    &format!(
                        "嗅探进行中（剩余 {remaining_secs} 秒）· 已锁定 {} 个候选特征字节",
                        st.candidates.len()
                    ),
                );
            }
            ProbeEvent::Finished { candidates } => {
                st.candidates = candidates;
                refresh_listbox(st);
                st.stop_probe();
                unsafe {
                    let _ = KillTimer(hwnd, POLL_TIMER_ID);
                }
                set_text(st.start_btn, "重新开始 30 秒嗅探");
                if st.candidates.is_empty() {
                    set_text(
                        st.status_hwnd,
                        "嗅探完成，未检测到符合电量区间（0~100 / 0~10）的变化字节。可重试并插拔充电线。",
                    );
                } else {
                    set_text(
                        st.status_hwnd,
                        "嗅探完成！请在列表中选择与设备当前大致电量吻合的项，确认名称后点击“保存选中规则”。",
                    );
                }
            }
            ProbeEvent::Error(err) => {
                st.stop_probe();
                unsafe {
                    let _ = KillTimer(hwnd, POLL_TIMER_ID);
                }
                set_text(st.start_btn, "重新开始 30 秒嗅探");
                set_text(st.status_hwnd, &format!("嗅探出错：{err}"));
            }
        }
    }
}

fn refresh_listbox(st: &WizardState) {
    unsafe {
        let _ = SendMessageW(st.list_hwnd, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    }
    for cand in &st.candidates {
        let line = format!(
            "{} | {:04X}:{:04X} UP=0x{:04X} Rpt=0x{:02X} Off={} Mask=0x{:02X} -> 约 {}% (raw={}/{})",
            cand.device_name,
            cand.vid,
            cand.pid,
            cand.usage_page,
            cand.report_id,
            cand.byte_offset,
            cand.bitmask,
            cand.estimated_percent(),
            cand.current_raw,
            cand.suggested_scale_max
        );
        let wide = to_wide_null(&line);
        unsafe {
            let _ = SendMessageW(
                st.list_hwnd,
                LB_ADDSTRING,
                WPARAM(0),
                LPARAM(wide.as_ptr() as isize),
            );
        }
    }
    unsafe {
        let _ = EnableWindow(st.save_btn, !st.candidates.is_empty());
    }
}

fn save_selected_candidate(hwnd: HWND, st: &mut WizardState) {
    let sel = unsafe { SendMessageW(st.list_hwnd, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
    if sel < 0 || (sel as usize) >= st.candidates.len() {
        set_text(st.status_hwnd, "请先在列表中点击选中一条候选特征规则。");
        return;
    }
    let cand = &st.candidates[sel as usize];
    let mut name_buf = [0u16; 128];
    let len = unsafe { GetWindowTextW(st.name_hwnd, &mut name_buf) as usize };
    let custom_name = from_wide_slice(&name_buf[..len]).trim().to_string();
    let final_name = if custom_name.is_empty() {
        cand.device_name.clone()
    } else {
        custom_name
    };

    let rule = cand.to_rule(final_name);
    let _ = st.ui_cmd_tx.send(UiCommand::AddCustomHidRule(rule));
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let wide = to_wide_null(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}
