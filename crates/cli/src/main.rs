//! The `unblame` command.
//!
//! It reads a config file that lists the services of a system and how to
//! start each one. `unblame check` starts them all once, to show that the
//! file works. `unblame record` saves the traffic between them, and
//! `unblame judge` finds the change that caused the failures in a recording.
//!
//! Every service runs in a fresh copy: unblame picks free ports, gives each
//! service a folder of its own, and stops everything again when it is done,
//! also if it is killed. See [`guard`] for how. The services of a copy that
//! check or judge starts share a network namespace of their own, so they
//! cannot reach other machines.
//!
//! Everything unblame prints goes through [`say`] and [`tell`], not
//! `println!` and `eprintln!`. Those two panic when nobody reads the output
//! any more, such as after `unblame check | head -1`.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod check;
mod config;
mod copy;
mod guard;
mod json;
mod judge;
mod record;

use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

/// Prints a line to the normal output. If nobody reads it any more, the line
/// is lost and unblame goes on, so it still stops every service it started
/// and exits with the code it would have had.
pub(crate) fn say(line: impl Display) {
    let _ = writeln!(io::stdout(), "{line}");
}

/// Prints a line to the error output, the same way as [`say`].
pub(crate) fn tell(line: impl Display) {
    let _ = writeln!(io::stderr(), "{line}");
}

const HELP: &str = "\
unblame finds which change broke your services, by replaying their traffic
with one change undone at a time.

Usage:
  unblame check [--config <file>]
  unblame record [--config <file>] <recording> [-- <command>...]
  unblame judge [--config <file>] [--replays <n>] [--json] <recording>

Commands:
  check   Start every service in the config file once, wait until each one
          accepts connections, and stop them again
  record  Start the new version of every service, with a recorder in front
          of each HTTP service, and save their traffic in <recording>, a
          new file. Records until you press Enter or Ctrl-C. With a
          command, runs it and stops when it ends. The command finds the
          address to send to in UNBLAME_ENTRY. The recording holds
          everything the services send, so keep it private. A service that
          sends nothing for 5 seconds counts as failed. Set `timeout` in
          the config file to give it longer.
  judge   Replay a recording with the change to one service undone at a
          time, and name the change that caused the failures. If none is
          the cause alone, find the changes that must be undone together

Options:
  -c, --config <file>   The config file [default: unblame.conf]
      --replays <n>     How many times judge runs each replay, from 1 to
                        100 [default: 3]
      --json            Print the report of judge as one JSON object. The
                        user guide describes its fields
  -h, --help            Show this help
  -V, --version         Show the version

Exit codes:
  0   Done, and no problem found. For judge: a cause was found
  1   A problem with the config file, the recording or a service
  2   A wrong command line
  3   judge found no cause

New to unblame? Start with the user guide:
https://github.com/Diafyx/unblame/blob/main/docs/guide.md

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
    Record(record::Args),
    Judge(judge::Judging),
    Guard,
    Network,
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let action = match parse_args(&args) {
        Ok(action) => action,
        Err(error) => {
            tell(format_args!(
                "error: {error}\nRun `unblame --help` to see how to use it."
            ));
            return ExitCode::from(USAGE_ERROR);
        }
    };
    let result = match action {
        Action::Help => {
            say(HELP);
            Ok(())
        }
        Action::Version => {
            say(format_args!("unblame {}", env!("CARGO_PKG_VERSION")));
            Ok(())
        }
        Action::Check(path) => check::run(&path),
        Action::Record(args) => record::run(&args),
        Action::Judge(judging) => return judge::main(&judging),
        Action::Guard => {
            guard::run();
            Ok(())
        }
        Action::Network => {
            // Before anything else, while the process has one thread.
            unblame_netns::run_holder();
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tell(format_args!("error: {error}"));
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
        Some(copy::NETWORK_COMMAND) if rest.is_empty() => Ok(Action::Network),
        Some("record") => Ok(record::parse(rest)?.map_or(Action::Help, Action::Record)),
        Some(record::WORKER) => record::parse_worker(rest).map(Action::Record),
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
        Some("judge") => Ok(judge::parse(rest)?.map_or(Action::Help, Action::Judge)),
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
        assert_eq!(parse(&[copy::NETWORK_COMMAND]), Ok(Action::Network));
        assert_eq!(parse(&["record", "--help"]), Ok(Action::Help));
        assert!(matches!(
            parse(&["record", "a.unblame"]),
            Ok(Action::Record(_))
        ));
        assert!(matches!(
            parse(&[record::WORKER, "7", "a.unblame"]),
            Ok(Action::Record(record::Args { group: Some(7), .. }))
        ));
        assert_eq!(parse(&["judge", "-h"]), Ok(Action::Help));
        assert!(matches!(parse(&["judge", "a"]), Ok(Action::Judge(_))));
        assert!(parse(&["judge"]).is_err());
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
            &[copy::NETWORK_COMMAND, "x"],
        ] {
            assert!(parse(args).is_err(), "accepted {args:?}");
        }
    }

    #[test]
    fn the_help_names_every_command_and_exit_code() {
        assert!(HELP.contains("unblame check"));
        assert!(HELP.contains("unblame record"));
        assert!(HELP.contains("unblame judge"));
        assert!(!HELP.contains(guard::COMMAND), "the guard is internal");
        assert!(
            !HELP.contains(copy::NETWORK_COMMAND),
            "the holder is internal"
        );
        assert!(
            !HELP.contains(record::WORKER),
            "the recording process is internal"
        );
        for code in ["0 ", "1 ", "2 ", "3 "] {
            assert!(HELP.contains(&format!("  {code}")), "{code}");
        }
    }

    #[test]
    fn the_help_points_to_the_guide_and_the_config_reference() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../");
        for path in ["docs/guide.md", "crates/cli/CONFIG.md"] {
            let link = format!("https://github.com/Diafyx/unblame/blob/main/{path}");
            assert!(HELP.contains(&link), "{link}");
            assert!(
                std::path::Path::new(root).join(path).is_file(),
                "{path} is gone"
            );
        }
    }
}
