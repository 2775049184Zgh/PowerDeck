use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::win32::notify::get_roaming_appdata_dir;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

static DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);
static LOG_STATE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub fn init(debug: bool) {
    DEBUG_ENABLED.store(debug, Ordering::Relaxed);
    if debug {
        if let Some(mut dir) = get_roaming_appdata_dir() {
            dir.push("PowerDeck");
            let _ = fs::create_dir_all(&dir);
            dir.push("powerdeck.log");
            let _ = LOG_STATE.set(Mutex::new(Some(dir)));
            log_line("INFO", "PowerDeck debug logging enabled");
        }
    }
}

pub fn is_enabled() -> bool {
    DEBUG_ENABLED.load(Ordering::Relaxed)
}

pub fn log_line(level: &str, msg: &str) {
    if !is_enabled() {
        return;
    }
    let Some(lock) = LOG_STATE.get() else {
        return;
    };
    let Ok(guard) = lock.lock() else {
        return;
    };
    let Some(ref path) = *guard else {
        return;
    };

    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_BYTES {
            let bak = path.with_extension("log.bak");
            let _ = fs::remove_file(&bak);
            let _ = fs::rename(path, &bak);
        }
    }

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{secs}] [{level}] {msg}");
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        if $crate::core::logging::is_enabled() {
            $crate::core::logging::log_line("INFO", &format!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        if $crate::core::logging::is_enabled() {
            $crate::core::logging::log_line("WARN", &format!($($arg)*));
        }
    };
}
