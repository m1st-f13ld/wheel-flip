//! Автозапуск: установка, удаление и состояние.
//!
//! `install` оформляет программу как крошечное приложение `Wheelflip.app`
//! (тогда в настройках разрешений macOS видно понятное имя) и регистрирует
//! его в launchd как LaunchAgent: launchd запускает wheelflip при входе в
//! систему и перезапускает, если тот вдруг завершится.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use std::{env, thread};

use crate::Context;
use crate::log::log;
use crate::scroll::Axes;
use crate::tap::{LOG_REVOKED, LOG_STARTED, LOG_TAP_ON, LOG_WAITING};

/// Имя задачи в launchd; оно же — идентификатор приложения (bundle id).
pub const LABEL: &str = "local.wheelflip";
/// Имя приложения, которое macOS показывает в настройках.
pub const APP_NAME: &str = "Wheelflip";
const EXECUTABLE: &str = "wheelflip";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const LAUNCHCTL: &str = "/bin/launchctl";
const CODESIGN: &str = "/usr/bin/codesign";
const TCCUTIL: &str = "/usr/bin/tccutil";
const DEFAULTS: &str = "/usr/bin/defaults";
const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/\
                          LaunchServices.framework/Support/lsregister";
const ACCESSIBILITY_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

/// Где что лежит.
pub struct Paths {
    /// `~/Library/Application Support/Wheelflip`
    support_dir: PathBuf,
    /// `…/Wheelflip.app`
    app: PathBuf,
    /// `…/Wheelflip.app/Contents/MacOS/wheelflip`
    app_executable: PathBuf,
    /// Файл блокировки против второго экземпляра.
    lock_file: PathBuf,
    /// `~/Library/LaunchAgents/local.wheelflip.plist`
    agent_plist: PathBuf,
    /// `~/Library/Logs/wheelflip.log`
    log_file: PathBuf,
}

impl Paths {
    pub fn new() -> Result<Self, String> {
        let home = env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .ok_or("не задана переменная окружения HOME")?;
        let library = home.join("Library");
        let support_dir = library.join("Application Support").join(APP_NAME);
        let app = support_dir.join(format!("{APP_NAME}.app"));
        Ok(Self {
            app_executable: app.join("Contents/MacOS").join(EXECUTABLE),
            lock_file: support_dir.join("wheelflip.lock"),
            agent_plist: library.join("LaunchAgents").join(format!("{LABEL}.plist")),
            log_file: library.join("Logs/wheelflip.log"),
            app,
            support_dir,
        })
    }
}

// ─── Один экземпляр ──────────────────────────────────────────────────────────

/// Не даёт работать двум `run` одновременно: два перехвата перевернули бы
/// колесо дважды, и всё вернулось бы как было. Блокировка держится, пока
/// жив возвращённый файл (и снимается системой, если процесс завершится).
pub fn lock_instance() -> Result<File, String> {
    let paths = Paths::new()?;
    fs::create_dir_all(&paths.support_dir)
        .context(|| format!("не удалось создать {}", paths.support_dir.display()))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock_file)
        .context(|| format!("не удалось открыть {}", paths.lock_file.display()))?;

    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) if io::stdin().is_terminal() => Err(
            "wheelflip уже работает (видимо, через автозапуск — см. `wheelflip status`). \
             Второй экземпляр перевернул бы прокрутку обратно."
                .into(),
        ),
        Err(TryLockError::WouldBlock) => {
            // Запущены не из терминала (launchd или двойной щелчок): спокойно
            // ждём, пока первый экземпляр завершится, и подменяем его.
            log!("Другой экземпляр wheelflip уже работает — жду, пока он завершится.");
            file.lock()
                .context(|| "не удалось дождаться блокировки".into())?;
            Ok(file)
        }
        Err(TryLockError::Error(error)) => Err(format!(
            "не удалось заблокировать {}: {error}",
            paths.lock_file.display()
        )),
    }
}

fn instance_running(paths: &Paths) -> bool {
    File::open(&paths.lock_file)
        .map(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
        .unwrap_or(false)
}

// ─── install ─────────────────────────────────────────────────────────────────

pub fn install(axes: Axes) -> Result<(), String> {
    let paths = Paths::new()?;
    let current = env::current_exe().context(|| "не удалось узнать путь к программе".into())?;
    // Читаем себя в память заранее: install мог быть запущен из уже
    // установленной копии, которую мы сейчас удалим.
    let binary =
        fs::read(&current).context(|| format!("не удалось прочитать {}", current.display()))?;

    println!("Устанавливаю wheelflip {VERSION}…");
    let previous_signature = code_directory_hash(&paths.app);
    stop_agent();

    build_app(&paths, &binary)?;
    println!("  ✓ приложение: {}", paths.app.display());

    succeeded(Command::new(LSREGISTER).arg("-f").arg(&paths.app));
    let signature = code_directory_hash(&paths.app);
    if previous_signature.is_none() || previous_signature != signature {
        // Другая сборка для macOS — другая программа: прежнее разрешение к ней
        // не подходит, хотя в настройках может выглядеть включённым. Убираем
        // старые записи, чтобы macOS спросила заново и не было путаницы.
        // («All» — потому что вместе с «Универсальным доступом» macOS
        // записывает и связанные права: PostEvent и ListenEvent.)
        let reset = succeeded(Command::new(TCCUTIL).args(["reset", "All", LABEL]));
        if !reset && previous_signature.is_some() {
            println!(
                "  ! не удалось сбросить прежнее разрешение. Если {APP_NAME} в списке\n    \
                 «Универсальный доступ» включён, но не работает, удалите его кнопкой «−»\n    \
                 и выполните install ещё раз."
            );
        }
    }

    write_file(&paths.agent_plist, agent_plist(&paths, axes))?;
    println!("  ✓ автозапуск: {}", paths.agent_plist.display());

    let log_offset = fs::metadata(&paths.log_file).map(|m| m.len()).unwrap_or(0);
    start_agent(&paths)?;
    println!("  ✓ запущен ({})\n", paths.log_file.display());

    match wait_for_report(&paths, log_offset, Duration::from_secs(5)) {
        Report::Working => println!(
            "Готово, всё работает: колесо мыши — традиционная прокрутка, тачпад — натуральная."
        ),
        Report::NeedsPermission => println!(
            "Остался один шаг — разрешение (macOS не позволяет программам выдавать его себе).\n\
             Появится окно с просьбой {APP_NAME} об управлении компьютером: нажмите\n\
             «Открыть Системные настройки» и включите {APP_NAME} в списке «Универсальный доступ».\n\
             Если окна нет, откройте настройки сами:\n\
             \x20 open \"{ACCESSIBILITY_SETTINGS}\"\n\n\
             Как только разрешение включено, wheelflip начинает работать сам.\n\
             Проверить: wheelflip status"
        ),
        Report::Silent => {
            println!("wheelflip запущен, но пока ничего не сообщил. Проверить: wheelflip status")
        }
    }
    Ok(())
}

fn build_app(paths: &Paths, binary: &[u8]) -> Result<(), String> {
    // Удаляем приложение целиком, а не перезаписываем файл на месте: macOS
    // кэширует подпись открытых файлов, и подмена «на месте» её путает.
    if paths.app.exists() {
        fs::remove_dir_all(&paths.app)
            .context(|| format!("не удалось удалить {}", paths.app.display()))?;
    }
    write_file(&paths.app.join("Contents/Info.plist"), info_plist())?;
    write_file(&paths.app_executable, binary)?;
    fs::set_permissions(&paths.app_executable, fs::Permissions::from_mode(0o755)).context(
        || {
            format!(
                "не удалось сделать исполняемым {}",
                paths.app_executable.display()
            )
        },
    )?;

    // Подписываем приложение целиком подписью «ad hoc» (без сертификата).
    // cargo подписывает только сам исполняемый файл, а macOS сверяет
    // приложение вместе с Info.plist и по этой подписи узнаёт его в списке
    // разрешений.
    run(Command::new(CODESIGN)
        .args(["--force", "--sign", "-", "--identifier", LABEL])
        .arg(&paths.app))?;
    Ok(())
}

fn info_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>{LABEL}</string>
	<key>CFBundleName</key>
	<string>{APP_NAME}</string>
	<key>CFBundleDisplayName</key>
	<string>{APP_NAME}</string>
	<key>CFBundleExecutable</key>
	<string>{EXECUTABLE}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{VERSION}</string>
	<key>CFBundleVersion</key>
	<string>{VERSION}</string>
	<key>LSMinimumSystemVersion</key>
	<string>11.0</string>
	<!-- Фоновая программа: без значка в Dock и без меню. -->
	<key>LSUIElement</key>
	<true/>
</dict>
</plist>
"#
    )
}

fn agent_plist(paths: &Paths, axes: Axes) -> String {
    let mut arguments = vec![
        paths.app_executable.to_string_lossy().into_owned(),
        "run".to_owned(),
    ];
    if !axes.horizontal {
        arguments.push("--no-horizontal".to_owned());
    }
    let arguments: String = arguments
        .iter()
        .map(|argument| format!("\t\t<string>{}</string>\n", xml_escape(argument)))
        .collect();
    let log = xml_escape(&paths.log_file.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
{arguments}	</array>
	<!-- Под этим именем агент виден в «Объектах входа» Системных настроек. -->
	<key>AssociatedBundleIdentifiers</key>
	<array>
		<string>{LABEL}</string>
	</array>
	<!-- Запускать при входе в систему и перезапускать, если процесс завершился. -->
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<!-- Агент стоит на пути каждого события прокрутки: никаких фоновых ограничений. -->
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
}

/// Отпечаток подписи (CDHash), по которому macOS узнаёт программу в списке
/// разрешений. Изменился отпечаток — для macOS это уже другая программа.
fn code_directory_hash(app: &Path) -> Option<String> {
    if !app.exists() {
        return None;
    }
    let output = Command::new(CODESIGN).arg("-dvvv").arg(app).output().ok()?;
    // codesign печатает сведения о подписи в stderr.
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .map(str::to_owned)
}

enum Report {
    Working,
    NeedsPermission,
    Silent,
}

/// Ждёт, что новый экземпляр напишет в журнал: работает он или ждёт разрешения.
fn wait_for_report(paths: &Paths, log_offset: u64, timeout: Duration) -> Report {
    let deadline = Instant::now() + timeout;
    loop {
        let fresh = read_from(&paths.log_file, log_offset);
        if fresh.contains(LOG_TAP_ON) {
            return Report::Working;
        }
        if fresh.contains(LOG_WAITING) {
            return Report::NeedsPermission;
        }
        if Instant::now() >= deadline {
            return Report::Silent;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

// ─── uninstall ───────────────────────────────────────────────────────────────

pub fn uninstall() -> Result<(), String> {
    let paths = Paths::new()?;
    stop_agent();
    remove_file(&paths.agent_plist)?;
    let permission_removed = succeeded(Command::new(TCCUTIL).args(["reset", "All", LABEL]));
    if paths.app.exists() {
        succeeded(Command::new(LSREGISTER).arg("-u").arg(&paths.app));
    }
    if paths.support_dir.exists() {
        fs::remove_dir_all(&paths.support_dir)
            .context(|| format!("не удалось удалить {}", paths.support_dir.display()))?;
    }
    remove_file(&paths.log_file)?;

    println!("wheelflip удалён: автозапуск выключен, приложение и журнал удалены.");
    if !permission_removed {
        println!(
            "Если в «Универсальном доступе» осталась строка {APP_NAME}, удалите её кнопкой «−»."
        );
    }
    println!("Папка с исходниками не тронута.");
    Ok(())
}

// ─── status ──────────────────────────────────────────────────────────────────

pub fn status() -> Result<(), String> {
    let paths = Paths::new()?;
    println!("wheelflip {VERSION}\n");

    if natural_scrolling_enabled() {
        println!("Натуральная прокрутка в macOS: включена — так и нужно.");
    } else {
        println!(
            "Натуральная прокрутка в macOS: выключена. wheelflip рассчитан на включённую:\n\
             тогда тачпад натуральный, а колесо мыши — традиционное."
        );
    }

    let installed = paths.agent_plist.exists() && paths.app_executable.exists();
    if installed {
        println!("Автозапуск: установлен ({}).", paths.app.display());
        match agent_info() {
            Some(AgentInfo { pid: Some(pid), .. }) => {
                println!(
                    "Агент: работает, pid {pid}. {}",
                    describe_state(&paths.log_file)
                )
            }
            Some(info) => println!(
                "Агент: загружен, но не работает (состояние «{}», последний код выхода {}).",
                info.state.as_deref().unwrap_or("?"),
                info.last_exit.as_deref().unwrap_or("?"),
            ),
            None => println!("Агент: не загружен в launchd. Перезапустить: wheelflip install"),
        }
    } else {
        println!("Автозапуск: не установлен. Установить: wheelflip install");
        if instance_running(&paths) {
            println!("При этом wheelflip run запущен вручную в каком-то терминале.");
        }
    }

    let log = read_from(&paths.log_file, 0);
    let tail = last_lines(&log, 8);
    if !tail.is_empty() {
        println!("\nПоследние записи журнала ({}):", paths.log_file.display());
        for line in tail {
            println!("  {line}");
        }
    }
    Ok(())
}

/// Состояние работающего агента по последним маркерам в журнале.
fn describe_state(log_file: &Path) -> String {
    let log = read_from(log_file, 0);
    let since_start = log.rfind(LOG_STARTED).map_or(log.as_str(), |at| &log[at..]);
    let last = [LOG_WAITING, LOG_TAP_ON, LOG_REVOKED]
        .into_iter()
        .filter_map(|marker| since_start.rfind(marker).map(|at| (at, marker)))
        .max();
    match last {
        Some((_, LOG_TAP_ON)) => "Колесо мыши переворачивается.".to_owned(),
        Some((_, LOG_WAITING | LOG_REVOKED)) => {
            format!("Ждёт разрешения «Универсальный доступ» для {APP_NAME}.")
        }
        _ => String::new(),
    }
}

struct AgentInfo {
    pid: Option<u32>,
    state: Option<String>,
    last_exit: Option<String>,
}

fn agent_info() -> Option<AgentInfo> {
    let output = Command::new(LAUNCHCTL)
        .arg("print")
        .arg(service_target())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // Свойства самой задачи идут первыми, вложенные разделы — после.
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let value = line
                .trim()
                .strip_prefix(name)?
                .trim_start()
                .strip_prefix('=')?;
            Some(value.trim().to_owned())
        })
    };
    Some(AgentInfo {
        pid: field("pid").and_then(|pid| pid.parse().ok()),
        state: field("state"),
        last_exit: field("last exit code"),
    })
}

// ─── launchd ─────────────────────────────────────────────────────────────────

fn gui_domain() -> String {
    // SAFETY: getuid не может завершиться ошибкой.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn service_target() -> String {
    format!("{}/{LABEL}", gui_domain())
}

fn agent_loaded() -> bool {
    succeeded(Command::new(LAUNCHCTL).arg("print").arg(service_target()))
}

/// Выгружает агента из launchd (и тем самым останавливает), если он загружен.
fn stop_agent() {
    if !succeeded(Command::new(LAUNCHCTL).arg("bootout").arg(service_target())) {
        return;
    }
    // bootout возвращается раньше, чем launchd полностью выгрузит задачу.
    let deadline = Instant::now() + Duration::from_secs(5);
    while agent_loaded() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
}

fn start_agent(paths: &Paths) -> Result<(), String> {
    // Сразу после bootout launchd бывает ещё «занят» — пробуем несколько раз.
    let mut last_error = String::new();
    for _ in 0..10 {
        let output = Command::new(LAUNCHCTL)
            .arg("bootstrap")
            .arg(gui_domain())
            .arg(&paths.agent_plist)
            .output()
            .context(|| format!("не удалось запустить {LAUNCHCTL}"))?;
        if output.status.success() {
            return Ok(());
        }
        last_error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        thread::sleep(Duration::from_millis(300));
    }
    Err(format!("launchd не смог запустить агента: {last_error}"))
}

/// Включена ли «Натуральная прокрутка» в настройках macOS.
pub fn natural_scrolling_enabled() -> bool {
    // Ключа нет, пока настройку ни разу не меняли; по умолчанию она включена.
    Command::new(DEFAULTS)
        .args(["read", "-g", "com.apple.swipescrolldirection"])
        .output()
        .map(|output| {
            let value = String::from_utf8_lossy(&output.stdout);
            !(output.status.success() && matches!(value.trim(), "0" | "false" | "NO"))
        })
        .unwrap_or(true)
}

// ─── Мелочи ──────────────────────────────────────────────────────────────────

/// Запускает команду и возвращает её вывод; ненулевой код выхода — ошибка.
fn run(command: &mut Command) -> Result<Output, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .context(|| format!("не удалось запустить {program}"))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(format!(
            "{program} завершился с ошибкой: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Запускает команду молча; true, если она завершилась успешно.
fn succeeded(command: &mut Command) -> bool {
    command.output().is_ok_and(|output| output.status.success())
}

fn write_file(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .context(|| format!("не удалось создать {}", parent.display()))?;
    }
    fs::write(path, contents).context(|| format!("не удалось записать {}", path.display()))
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("не удалось удалить {}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Содержимое файла начиная с `offset` (пустая строка, если файла нет).
fn read_from(path: &Path, offset: u64) -> String {
    let mut bytes = Vec::new();
    if let Ok(mut file) = File::open(path)
        && file.seek(SeekFrom::Start(offset)).is_ok()
    {
        let _ = file.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn last_lines(text: &str, count: usize) -> Vec<&str> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(count)..].to_vec()
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths() -> Paths {
        let home = PathBuf::from("/Users/test & <co>");
        let support_dir = home.join("Library/Application Support/Wheelflip");
        let app = support_dir.join("Wheelflip.app");
        Paths {
            app_executable: app.join("Contents/MacOS/wheelflip"),
            lock_file: support_dir.join("wheelflip.lock"),
            agent_plist: home.join("Library/LaunchAgents/local.wheelflip.plist"),
            log_file: home.join("Library/Logs/wheelflip.log"),
            app,
            support_dir,
        }
    }

    #[test]
    fn agent_plist_escapes_paths_and_passes_options() {
        let plist = agent_plist(
            &test_paths(),
            Axes {
                vertical: true,
                horizontal: false,
            },
        );
        assert!(plist.contains(
            "<string>/Users/test &amp; &lt;co&gt;/Library/Application Support/Wheelflip/\
             Wheelflip.app/Contents/MacOS/wheelflip</string>"
        ));
        assert!(plist.contains("<string>run</string>\n\t\t<string>--no-horizontal</string>"));
        assert!(!plist.contains("test & <co>"));
    }

    #[test]
    fn agent_plist_without_options() {
        let plist = agent_plist(&test_paths(), Axes::BOTH);
        assert!(plist.contains("<string>run</string>\n\t</array>"));
    }

    #[test]
    fn last_lines_skips_blank_lines() {
        assert_eq!(last_lines("a\n\nb\nc\n\n", 2), ["b", "c"]);
        assert_eq!(last_lines("a\n", 5), ["a"]);
        assert!(last_lines("", 3).is_empty());
    }
}
