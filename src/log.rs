//! Журнал с отметками времени.
//!
//! Пишем в stderr: в терминале это видно сразу, а при автозапуске launchd
//! направляет stderr в `~/Library/Logs/wheelflip.log`.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Как `eprintln!`, но с датой и временем в начале строки.
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}
pub(crate) use log;

pub fn write(message: fmt::Arguments) {
    eprintln!("{} {message}", timestamp());
}

/// Например, «2026-11-27 14:03:05».
pub fn timestamp() -> String {
    let (tm, _) = local_now();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Например, «14:03:05.123» — для построчного вывода `wheelflip monitor`.
pub fn clock() -> String {
    let (tm, millis) = local_now();
    format!(
        "{:02}:{:02}:{:02}.{millis:03}",
        tm.tm_hour, tm.tm_min, tm.tm_sec
    )
}

/// Местное время и миллисекунды.
fn local_now() -> (libc::tm, u32) {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = since_epoch.as_secs() as libc::time_t;
    // SAFETY: localtime_r пишет только в переданную ему структуру.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    (tm, since_epoch.subsec_millis())
}
