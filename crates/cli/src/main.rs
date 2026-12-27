//! The `unblame` command.
//!
//! It reads a config file that lists the services of a system and how to
//! start each one. `unblame check` starts them all once, to show that the
//! file works. Recording and finding the cause come next.
//!
//! Every service runs in a fresh copy: unblame picks free ports, gives each
//! service a folder of its own, and stops everything again when it is done,
//! also if it is killed. See [`guard`] for how.

mod check;
mod config;
mod copy;
mod guard;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
unblame finds which change broke your services, by replaying their traffic
with one change undone at a time.

Usage:
  unblame check [--config <file>]

Commands:
  check   Start every service in the config file once, wait until each one
          accepts connections, and stop them again

Options:
  -c, --config <file>   The config file [default: unblame.conf]
  -h, --help            Show this help
  -V, --version         Show the version

Exit codes:
  0   Done, and no problem found
  1   A problem with the config file or with a service
  2   A wrong command line

The config file is explained at
https://github.com/Diafyx/unblame/blob/main/crates/cli/CONFIG.md";

/// Exit code for a wrong command line.
const USAGE_ERROR: u8 = 2;

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    Version,
    Check(PathBuf),
    Guard,
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let action = match parse_args(&args) {
        Ok(action) => action,
        Err(error) => {
            eprintln!("error: {error}\nRun `unblame --help` to see how to use it.");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    let result = match action {
        Action::Help => {
            println!("{HELP}");
            Ok(())
        }
        Action::Version => {
            println!("unblame {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Action::Check(path) => check::run(&path),
        Action::Guard => {
            guard::run();
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_args(args: &[OsString]) -> Result<Action, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("no command given".to_owned());
    };
    match command.to_str() {
        Some("-h" | "--help" | "help") => Ok(Action::Help),
        Some("-V" | "--version") => Ok(Action::Version),
        Some(guard::COMMAND) if rest.is_empty() => Ok(Action::Guard),
        Some("check") => {
            let mut config = None;
            let mut rest = rest.iter();
            while let Some(arg) = rest.next() {
                match arg.to_str() {
                    Some("-h" | "--help") => return Ok(Action::Help),
                    Some("-c" | "--config") => {
                        let Some(path) = rest.next() else {
                            return Err("--config needs a file name".to_owned());
                        };
                        if config.replace(PathBuf::from(path)).is_some() {
                            return Err("--config is given twice".to_owned());
                        }
                    }
                    _ => {
                        return Err(format!(
                            "unknown option `{}` for check",
                            arg.to_string_lossy()
                        ));
                    }
                }
            }
            Ok(Action::Check(
                config.unwrap_or_else(|| PathBuf::from(config::DEFAULT_FILE)),
            ))
        }
        _ => Err(format!("unknown command `{}`", command.to_string_lossy())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Action, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse_args(&args)
    }

    #[test]
    fn reads_the_command_line() {
        assert_eq!(parse(&["--help"]), Ok(Action::Help));
        assert_eq!(parse(&["-h"]), Ok(Action::Help));
        assert_eq!(parse(&["help"]), Ok(Action::Help));
        assert_eq!(parse(&["check", "--help"]), Ok(Action::Help));
        assert_eq!(parse(&["-V"]), Ok(Action::Version));
        assert_eq!(parse(&["--version"]), Ok(Action::Version));
        assert_eq!(parse(&["check"]), Ok(Action::Check("unblame.conf".into())));
        assert_eq!(
            parse(&["check", "-c", "a b.conf"]),
            Ok(Action::Check("a b.conf".into()))
        );
        assert_eq!(
            parse(&["check", "--config", "x"]),
            Ok(Action::Check("x".into()))
        );
        assert_eq!(parse(&[guard::COMMAND]), Ok(Action::Guard));
    }

    #[test]
    fn a_wrong_command_line_is_an_error() {
        for args in [
            &[][..],
            &["record"],
            &["Check"],
            &["check", "--config"],
            &["check", "-c", "a", "-c", "b"],
            &["check", "extra"],
            &["check", "--wait", "3"],
            &[guard::COMMAND, "x"],
        ] {
            assert!(parse(args).is_err(), "accepted {args:?}");
        }
    }

    #[test]
    fn the_help_names_every_command_and_exit_code() {
        assert!(HELP.contains("unblame check"));
        assert!(!HELP.contains(guard::COMMAND), "the guard is internal");
        for code in ["0 ", "1 ", "2 "] {
            assert!(HELP.contains(&format!("  {code}")), "{code}");
        }
    }
}
