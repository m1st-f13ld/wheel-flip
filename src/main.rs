//! wheelflip — традиционная прокрутка для колеса мыши при натуральной
//! прокрутке тачпада на macOS.
//!
//! В macOS одна галочка «Натуральная прокрутка» действует и на тачпад, и на
//! мышь. wheelflip встраивается в поток событий ввода, узнаёт прокрутку
//! колесом мыши и переворачивает её. Тачпад не трогает.

mod agent;
mod ffi;
mod log;
mod permissions;
mod scroll;
mod tap;

use std::fmt::Display;
use std::process::ExitCode;

use scroll::Axes;

const HELP: &str = "\
wheelflip — традиционная прокрутка для колеса мыши, натуральная — для тачпада.

Использование: wheelflip <команда> [параметры]

Команды:
  install     установить и запускать автоматически при входе в систему
  uninstall   остановить и удалить всё, что поставил install
  status      показать, работает ли wheelflip, и последние записи журнала
  monitor     печатать события прокрутки, ничего не меняя (диагностика)
  run         переворачивать колесо мыши, пока открыт этот терминал
              (так wheelflip запускает автозапуск; вручную нужно редко)
  help        эта справка
  version     версия

Параметры для install и run:
  --no-horizontal   не трогать горизонтальную прокрутку мыши

Журнал: ~/Library/Logs/wheelflip.log
";

enum Command {
    Run(Axes),
    Monitor,
    Install(Axes),
    Uninstall,
    Status,
    Help,
    Version,
    /// Служебная: проверить разрешение и ответить кодом выхода.
    CheckAccess,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("wheelflip: {error}\nСправка: wheelflip help");
            return ExitCode::from(2);
        }
    };

    let result = match command {
        Command::Run(axes) => tap::run(axes),
        Command::Monitor => tap::monitor(),
        Command::Install(axes) => agent::install(axes),
        Command::Uninstall => agent::uninstall(),
        Command::Status => agent::status(),
        Command::Help => {
            print!("{HELP}");
            Ok(())
        }
        Command::Version => {
            println!("wheelflip {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::CheckAccess => {
            return match permissions::is_trusted() {
                true => ExitCode::SUCCESS,
                false => ExitCode::from(1),
            };
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::log!("wheelflip: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    let command = match command.as_str() {
        "run" => return Ok(Command::Run(parse_axes(rest)?)),
        "install" => return Ok(Command::Install(parse_axes(rest)?)),
        "monitor" => Command::Monitor,
        "uninstall" => Command::Uninstall,
        "status" => Command::Status,
        "help" | "-h" | "--help" => Command::Help,
        "version" | "-V" | "--version" => Command::Version,
        permissions::CHECK_ACCESS_COMMAND => Command::CheckAccess,
        other => return Err(format!("неизвестная команда «{other}»")),
    };
    match rest.first() {
        Some(extra) => Err(format!("у этой команды нет параметра «{extra}»")),
        None => Ok(command),
    }
}

fn parse_axes(args: &[String]) -> Result<Axes, String> {
    let mut axes = Axes::BOTH;
    for arg in args {
        match arg.as_str() {
            "--no-horizontal" => axes.horizontal = false,
            other => return Err(format!("неизвестный параметр «{other}»")),
        }
    }
    Ok(axes)
}

/// Добавляет к ошибке пояснение, что именно не получилось.
trait Context<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T, String>;
}

impl<T, E: Display> Context<T> for Result<T, E> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T, String> {
        self.map_err(|error| format!("{}: {error}", what()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, String> {
        parse_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn no_arguments_shows_help() {
        assert!(matches!(parse(&[]), Ok(Command::Help)));
    }

    #[test]
    fn run_and_install_accept_axis_option() {
        assert!(matches!(parse(&["run"]), Ok(Command::Run(Axes::BOTH))));
        assert!(matches!(
            parse(&["install", "--no-horizontal"]),
            Ok(Command::Install(Axes {
                vertical: true,
                horizontal: false
            }))
        ));
    }

    #[test]
    fn rejects_unknown_input() {
        assert!(parse(&["fly"]).is_err());
        assert!(parse(&["run", "--fast"]).is_err());
        assert!(parse(&["status", "--no-horizontal"]).is_err());
    }
}
