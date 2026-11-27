//! Разрешение «Универсальный доступ» (Accessibility).
//!
//! Без него macOS не даёт программе изменять события ввода. Выдать его может
//! только сам пользователь в Системных настройках — программно нельзя.
//!
//! Подвох, найденный на практике: macOS отвечает процессу на вопрос «есть ли
//! разрешение» честно только в первый раз. Дальше — особенно после того, как
//! процесс показал окно с запросом — ответ берётся из памяти процесса, и
//! выданное разрешение он не замечает до перезапуска. Поэтому повторные
//! проверки делает свежий дочерний процесс, а получив разрешение, wheelflip
//! перезапускает себя (см. `tap::run`).

use std::env;
use std::ffi::c_void;
use std::process::{Command, Stdio};
use std::ptr;

use crate::ffi::*;

/// Скрытая служебная команда: проверить разрешение и ответить кодом выхода
/// (0 — есть, 1 — нет). Её запускает [`is_trusted_fresh`].
pub const CHECK_ACCESS_COMMAND: &str = "--check-access";

/// Есть ли у этого процесса разрешение. Никаких окон не показывает.
///
/// Честный ответ гарантирован только при первом вызове в процессе; для
/// повторных проверок есть [`is_trusted_fresh`].
///
/// Проверяем право «управлять событиями ввода» (служба TCC PostEvent): именно
/// его macOS сверяет, когда создаёт перехват, и выдаёт вместе с «Универсальным
/// доступом».
pub fn is_trusted() -> bool {
    CGPreflightPostEventAccess()
}

/// Проверяет разрешение в свежем дочернем процессе: ему macOS отвечает
/// по-настоящему, а для macOS он — часть wheelflip, так что проверяется
/// именно наше разрешение. `None` — если спросить не получилось.
pub fn is_trusted_fresh() -> Option<bool> {
    let program = env::current_exe().ok()?;
    let status = Command::new(program)
        .arg(CHECK_ACCESS_COMMAND)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Если разрешения нет, просит macOS показать системное окно с кнопкой
/// «Открыть Системные настройки» и добавить программу в список
/// «Универсальный доступ» (выключенной — включает пользователь).
pub fn request() -> bool {
    let keys: [*const c_void; 1] = [unsafe { kAXTrustedCheckOptionPrompt }];
    let values: [*const c_void; 1] = [unsafe { kCFBooleanTrue }];
    // SAFETY: словарь из одной пары «ключ → значение», оба — объекты CF,
    // которые живут всё время работы программы. Словарь освобождаем сами.
    unsafe {
        let options = CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        let trusted = AXIsProcessTrustedWithOptions(options) != 0;
        if !options.is_null() {
            CFRelease(options);
        }
        trusted
    }
}
