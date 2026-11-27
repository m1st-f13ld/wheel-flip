//! Перехват событий прокрутки (CGEventTap) и главный цикл программы.
//!
//! macOS пропускает каждое событие ввода через цепочку «перехватчиков»
//! (event taps). wheelflip встаёт в начало этой цепочки, смотрит только на
//! события прокрутки и у событий колеса мыши меняет знак сдвига. Всё
//! остальное, включая прокрутку тачпада, проходит без изменений.

use std::ffi::c_void;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64};
use std::time::{Duration, Instant};
use std::{env, process, ptr, thread};

use crate::ffi::*;
use crate::log::log;
use crate::scroll::{self, Axes, AxisReport, Snapshot, Source};
use crate::{agent, permissions};

/// Как часто главный цикл проверяет исправность перехвата, а пока его нет —
/// не появилось ли разрешение.
const HOUSEKEEPING: Duration = Duration::from_secs(2);

/// Пока перехват работает, разрешение перепроверяем реже: каждая проверка —
/// запуск маленького дочернего процесса и запрос к службе разрешений macOS.
const PERMISSION_RECHECK: Duration = Duration::from_secs(30);

/// Первые 10 минут после запуска разрешения ждём «внимательно» (проверка
/// каждые 2 секунды), дальше — раз в 10 секунд, чтобы зря не тратить ресурсы.
const PATIENT_WAIT: Duration = Duration::from_secs(600);
const SLOW_POLL: Duration = Duration::from_secs(10);

/// Сколько неудачных попыток подряд создать перехват терпим, прежде чем
/// выйти и дать launchd перезапустить wheelflip с чистого листа.
const MAX_TAP_FAILURES: u32 = 5;

// Фразы-маркеры журнала: по ним `install` и `status` узнают состояние агента.
pub const LOG_STARTED: &str = "запущен, pid";
pub const LOG_WAITING: &str = "Жду разрешения";
pub const LOG_TAP_ON: &str = "Перехват включён";
pub const LOG_REVOKED: &str = "Разрешение отозвано";

// Состояние, общее для главного цикла и колбэков перехвата. Колбэки macOS
// вызывает в этом же потоке, но атомики позволяют обойтись без `static mut`.
static FLIP_PORT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static FLIP_VERTICAL: AtomicBool = AtomicBool::new(true);
static FLIP_HORIZONTAL: AtomicBool = AtomicBool::new(true);
static WHEEL_EVENTS: AtomicU64 = AtomicU64::new(0);
static SMOOTH_EVENTS: AtomicU64 = AtomicU64::new(0);
static TAP_REVIVALS: AtomicU64 = AtomicU64::new(0);
static MONITOR_PORT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// `wheelflip run`: переворачивает прокрутку колеса мыши, пока процесс жив.
///
/// Если разрешения «Универсальный доступ» нет — просит его и ждёт. Как только
/// пользователь его включит, перезапускается сам и подключается к потоку
/// событий. Если разрешение отзовут — снимает перехват и снова ждёт.
pub fn run(axes: Axes) -> Result<(), String> {
    let _instance = agent::lock_instance()?;
    FLIP_VERTICAL.store(axes.vertical, Relaxed);
    FLIP_HORIZONTAL.store(axes.horizontal, Relaxed);

    log!(
        "wheelflip {} {LOG_STARTED} {}. Колесо мыши: переворачиваю {}.",
        env!("CARGO_PKG_VERSION"),
        process::id(),
        axes.describe()
    );
    if !agent::natural_scrolling_enabled() {
        log!(
            "Внимание: «Натуральная прокрутка» в настройках macOS выключена. wheelflip рассчитан \
             на включённую: тогда тачпад натуральный, а колесо мыши — традиционное."
        );
    }

    let started = Instant::now();
    let mut tap: Option<EventTap> = None;
    // Первый ответ о разрешении в процессе честный, поэтому спрашиваем прямо;
    // все следующие — через свежий дочерний процесс (см. `permissions`).
    let mut trusted = permissions::is_trusted();
    let mut last_permission_check = Instant::now();
    // Ждали разрешения в этом процессе — значит, macOS могла запомнить в нём
    // отказ, и подключаться будем уже после перезапуска начисто.
    let mut waited = false;
    let mut failures = 0;
    let mut wheel_confirmed = false;
    let mut smooth_confirmed = false;

    loop {
        match next_step(tap.is_some(), trusted, waited) {
            Step::Wait => {
                if !waited {
                    waited = true;
                    permissions::request();
                    log!(
                        "{LOG_WAITING} «Универсальный доступ»: Системные настройки → \
                         Конфиденциальность и безопасность → Универсальный доступ → включите «{}». \
                         Дальше wheelflip запустится сам.",
                        agent::APP_NAME
                    );
                }
            }
            Step::Restart => {
                log!("Разрешение получено — перезапускаюсь, чтобы подключиться к потоку событий.");
                return restart_self();
            }
            Step::Connect => {
                match EventTap::new(
                    kCGHeadInsertEventTap,
                    kCGEventTapOptionDefault,
                    flip_callback,
                ) {
                    Some(new_tap) => {
                        FLIP_PORT.store(new_tap.port, Release);
                        tap = Some(new_tap);
                        failures = 0;
                        log!(
                            "{LOG_TAP_ON}: колесо мыши — традиционная прокрутка, тачпад — без изменений."
                        );
                    }
                    None => {
                        failures += 1;
                        log!(
                            "macOS не дала подключиться к потоку событий \
                             (попытка {failures} из {MAX_TAP_FAILURES})."
                        );
                        if failures >= MAX_TAP_FAILURES {
                            return Err("не удалось подключиться к потоку событий; \
                                        выхожу, чтобы launchd перезапустил wheelflip"
                                .into());
                        }
                    }
                }
            }
            Step::Disconnect => {
                FLIP_PORT.store(ptr::null_mut(), Release);
                tap = None;
                waited = true;
                log!(
                    "{LOG_REVOKED}: перехват выключен. Включится сам, когда «{}» снова \
                     разрешат «Универсальный доступ».",
                    agent::APP_NAME
                );
            }
            Step::Maintain => {
                if let Some(active) = &tap
                    && !active.is_enabled()
                {
                    active.enable();
                    log!("Перехват оказался выключен — включил обратно.");
                }
            }
        }

        let revivals = TAP_REVIVALS.swap(0, Relaxed);
        if revivals > 0 {
            log!("macOS приостанавливала перехват ({revivals} раз) — каждый раз включал обратно.");
        }
        if !wheel_confirmed && WHEEL_EVENTS.load(Relaxed) > 0 {
            wheel_confirmed = true;
            log!("✓ Колесо мыши: прокрутка переворачивается.");
        }
        if !smooth_confirmed && SMOOTH_EVENTS.load(Relaxed) > 0 {
            smooth_confirmed = true;
            log!("✓ Тачпад: прокрутка проходит без изменений.");
        }

        if tap.is_some() {
            pump_events(HOUSEKEEPING);
        } else if started.elapsed() < PATIENT_WAIT {
            thread::sleep(HOUSEKEEPING);
        } else {
            thread::sleep(SLOW_POLL);
        }

        if tap.is_none() || last_permission_check.elapsed() >= PERMISSION_RECHECK {
            last_permission_check = Instant::now();
            // Не удалось спросить (например, программу как раз переустанавливают) —
            // считаем, что ничего не изменилось.
            trusted = permissions::is_trusted_fresh().unwrap_or(trusted);
        }
    }
}

/// Что делать на очередном круге главного цикла.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Разрешения нет: попросить его (один раз) и ждать.
    Wait,
    /// Разрешение появилось, пока ждали: перезапуститься начисто.
    Restart,
    /// Разрешение есть, перехвата нет: подключиться к потоку событий.
    Connect,
    /// Разрешение отозвали: снять перехват.
    Disconnect,
    /// Всё работает: следить, чтобы macOS не выключила перехват.
    Maintain,
}

fn next_step(connected: bool, trusted: bool, waited: bool) -> Step {
    match (connected, trusted) {
        (false, false) => Step::Wait,
        (false, true) if waited => Step::Restart,
        (false, true) => Step::Connect,
        (true, false) => Step::Disconnect,
        (true, true) => Step::Maintain,
    }
}

/// Перезапускает программу «на месте» (exec): тот же процесс для launchd, но
/// с чистым состоянием, как при новом запуске. Возвращается, только если не
/// получилось — тогда программа завершится, и launchd запустит её заново.
fn restart_self() -> Result<(), String> {
    let program = env::current_exe().map_err(|e| format!("не удалось перезапуститься: {e}"))?;
    let error = Command::new(program).args(env::args_os().skip(1)).exec();
    Err(format!("не удалось перезапуститься: {error}"))
}

/// Колбэк перехвата для `run`.
///
/// Должен отрабатывать мгновенно: пока он работает, событие ждёт. Поэтому
/// здесь ни журнала, ни выделения памяти — только счётчики для главного цикла.
unsafe extern "C" fn flip_callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: CGEventRef,
    _user_info: *mut c_void,
) -> CGEventRef {
    if event_type == kCGEventScrollWheel && !event.is_null() {
        // SAFETY: macOS передала живое событие прокрутки, которое можно менять.
        unsafe {
            if scroll::source(event) == Source::MouseWheel {
                let axes = Axes {
                    vertical: FLIP_VERTICAL.load(Relaxed),
                    horizontal: FLIP_HORIZONTAL.load(Relaxed),
                };
                scroll::invert(event, axes);
                WHEEL_EVENTS.fetch_add(1, Relaxed);
            } else {
                SMOOTH_EVENTS.fetch_add(1, Relaxed);
            }
        }
    } else if is_tap_disabled(event_type) {
        // macOS выключает перехват, если тот однажды ответил слишком медленно
        // (скажем, система была под нагрузкой). Сразу включаем обратно.
        revive(&FLIP_PORT);
        TAP_REVIVALS.fetch_add(1, Relaxed);
    }
    event
}

/// `wheelflip monitor`: печатает события прокрутки, ничего не меняя.
pub fn monitor() -> Result<(), String> {
    // В конце цепочки: видим события такими, какими их получат приложения,
    // то есть уже после wheelflip, если тот запущен.
    let tap = EventTap::new(
        kCGTailAppendEventTap,
        kCGEventTapOptionListenOnly,
        monitor_callback,
    )
    .ok_or(
        "macOS не дала подписаться на события прокрутки. Разрешите приложению, в котором \
             запущена команда (например, «Терминалу»), «Мониторинг ввода»: Системные настройки → \
             Конфиденциальность и безопасность.",
    )?;
    MONITOR_PORT.store(tap.port, Release);

    println!(
        "Покрутите колесо мыши и прокрутите двумя пальцами на тачпаде. Ctrl+C — выход.\n\
         «мышь»   — пошаговая прокрутка колесом: её wheelflip переворачивает;\n\
         «тачпад» — плавная прокрутка (тачпад, Magic Mouse): её wheelflip не трогает.\n\
         Числа: строки / точное значение / пиксели | ускоренное / «сырое» значение.\n\
         Если wheelflip запущен, здесь видны уже перевёрнутые значения.\n"
    );
    loop {
        pump_events(Duration::from_secs(3600));
    }
}

unsafe extern "C" fn monitor_callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: CGEventRef,
    _user_info: *mut c_void,
) -> CGEventRef {
    if event_type == kCGEventScrollWheel && !event.is_null() {
        // SAFETY: macOS передала живое событие прокрутки; мы его только читаем.
        let snapshot = unsafe { Snapshot::read(event) };
        print_snapshot(&snapshot);
    } else if is_tap_disabled(event_type) {
        revive(&MONITOR_PORT);
    }
    event
}

fn print_snapshot(s: &Snapshot) {
    let kind = match s.source {
        Source::MouseWheel => "мышь  ",
        Source::Continuous => "тачпад",
    };
    let mut line = format!(
        "{}  {kind}  ↕ {}",
        crate::log::clock(),
        describe_axis(&s.vertical)
    );
    if !s.horizontal.is_zero() {
        let _ = write!(line, "   ↔ {}", describe_axis(&s.horizontal));
    }
    let _ = write!(
        line,
        "   фаза {}/{}, отправитель pid {}",
        s.scroll_phase, s.momentum_phase, s.sender_pid
    );
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn describe_axis(a: &AxisReport) -> String {
    format!(
        "{:>3} / {:>7.3} / {:>4} | {:>8.3} / {:>8.3}",
        a.delta.lines, a.delta.fixed, a.delta.points, a.accelerated, a.raw
    )
}

/// Перехват событий прокрутки, подключённый к циклу событий текущего потока.
/// При удалении отключается и освобождается.
struct EventTap {
    port: CFMachPortRef,
    source: CFRunLoopSourceRef,
    run_loop: CFRunLoopRef,
}

impl EventTap {
    /// Возвращает `None`, если macOS отказала (обычно — нет разрешения).
    fn new(
        placement: CGEventTapPlacement,
        options: CGEventTapOptions,
        callback: CGEventTapCallBack,
    ) -> Option<Self> {
        let mask: CGEventMask = 1 << kCGEventScrollWheel;
        // SAFETY: обычные вызовы CoreFoundation/CoreGraphics. Каждый результат
        // проверяем на NULL; владение созданными объектами переходит к EventTap.
        unsafe {
            let port = CGEventTapCreate(
                kCGSessionEventTap,
                placement,
                options,
                mask,
                callback,
                ptr::null_mut(),
            );
            if port.is_null() {
                return None;
            }
            let source = CFMachPortCreateRunLoopSource(ptr::null(), port, 0);
            if source.is_null() {
                CFMachPortInvalidate(port);
                CFRelease(port.cast_const());
                return None;
            }
            let run_loop = CFRunLoopGetCurrent();
            CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes);
            CGEventTapEnable(port, true);
            Some(Self {
                port,
                source,
                run_loop,
            })
        }
    }

    fn is_enabled(&self) -> bool {
        unsafe { CGEventTapIsEnabled(self.port) }
    }

    fn enable(&self) {
        unsafe { CGEventTapEnable(self.port, true) }
    }
}

impl Drop for EventTap {
    fn drop(&mut self) {
        // SAFETY: объекты созданы в `new` и принадлежат только нам.
        unsafe {
            CGEventTapEnable(self.port, false);
            CFRunLoopRemoveSource(self.run_loop, self.source, kCFRunLoopCommonModes);
            CFMachPortInvalidate(self.port);
            CFRelease(self.source.cast_const());
            CFRelease(self.port.cast_const());
        }
    }
}

fn is_tap_disabled(event_type: CGEventType) -> bool {
    event_type == kCGEventTapDisabledByTimeout || event_type == kCGEventTapDisabledByUserInput
}

fn revive(port: &AtomicPtr<c_void>) {
    let port = port.load(Acquire);
    if !port.is_null() {
        unsafe { CGEventTapEnable(port, true) }
    }
}

/// Обрабатывает события в цикле текущего потока в течение `duration`.
fn pump_events(duration: Duration) {
    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, duration.as_secs_f64(), 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_without_permission() {
        assert_eq!(next_step(false, false, false), Step::Wait);
        assert_eq!(next_step(false, false, true), Step::Wait);
    }

    #[test]
    fn connects_at_once_when_permission_was_there_from_start() {
        assert_eq!(next_step(false, true, false), Step::Connect);
    }

    #[test]
    fn restarts_when_permission_arrives_after_waiting() {
        // Именно этот случай дважды не сработал без перезапуска.
        assert_eq!(next_step(false, true, true), Step::Restart);
    }

    #[test]
    fn disconnects_when_permission_is_revoked() {
        assert_eq!(next_step(true, false, false), Step::Disconnect);
        assert_eq!(next_step(true, false, true), Step::Disconnect);
    }

    #[test]
    fn keeps_working_while_permitted() {
        assert_eq!(next_step(true, true, false), Step::Maintain);
        assert_eq!(next_step(true, true, true), Step::Maintain);
    }
}
