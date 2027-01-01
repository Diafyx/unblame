//! `unblame judge`: replays a recording with the change to one service undone
//! at a time, and names the change that caused the failures.
//!
//! Every replay gets a fresh copy of every service. In a copy, at most one
//! service runs its old version. The others run their new one, as in the
//! recording. Only if no single change is the cause, the last copies run the
//! old version of every service that has one, and then of smaller sets of
//! them, to find the changes that must be undone together.

use crate::check;
use crate::config::{Command, Config, Service};
use crate::copy::Copy;
use crate::guard::Guard;
use crate::{say, tell};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use unblame_record::Exchange;

/// Exit code when every change was judged, but none is the cause.
pub const NO_CAUSE: u8 = 3;

/// The most replays the command line may ask for.
const MAX_REPLAYS: usize = 100;

/// What `unblame judge` is asked to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Judging {
    pub config: PathBuf,
    pub recording: PathBuf,
    /// How many times each replay runs.
    pub replays: usize,
    /// Whether the report is printed as JSON.
    pub json: bool,
}

/// Reads the command line after `judge`. `None` means that help was asked
/// for.
pub fn parse(args: &[OsString]) -> Result<Option<Judging>, String> {
    let mut config = None;
    let mut recording = None;
    let mut replays = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("-c" | "--config") => {
                let path = args.next().ok_or("--config needs a file name")?;
                if config.replace(PathBuf::from(path)).is_some() {
                    return Err("--config is given twice".to_owned());
                }
            }
            Some("--replays") => {
                let value = args.next().ok_or("--replays needs a number")?;
                let number = value
                    .to_str()
                    .and_then(|value| value.parse().ok())
                    .filter(|number| (1..=MAX_REPLAYS).contains(number))
                    .ok_or_else(|| {
                        format!(
                            "--replays must be a number from 1 to {MAX_REPLAYS}, not `{}`",
                            value.to_string_lossy()
                        )
                    })?;
                if replays.replace(number).is_some() {
                    return Err("--replays is given twice".to_owned());
                }
            }
            Some("--json") => {
                if json {
                    return Err("--json is given twice".to_owned());
                }
                json = true;
            }
            Some(option) if option.starts_with('-') => {
                return Err(format!("unknown option `{option}` for judge"));
            }
            _ => {
                if recording.replace(PathBuf::from(arg)).is_some() {
                    return Err("judge takes one recording".to_owned());
                }
            }
        }
    }
    Ok(Some(Judging {
        config: config.unwrap_or_else(|| PathBuf::from(crate::config::DEFAULT_FILE)),
        recording: recording.ok_or("judge needs the file of a recording")?,
        replays: replays.unwrap_or(unblame_judge::DEFAULT_TIMES),
        json,
    }))
}

/// Runs `unblame judge`, prints the report, and returns the exit code.
pub fn main(judging: &Judging) -> ExitCode {
    match run(judging) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(NO_CAUSE),
        Err(error) => {
            tell(format_args!("error: {error}"));
            ExitCode::FAILURE
        }
    }
}

/// Returns whether a cause was found.
fn run(judging: &Judging) -> Result<bool, String> {
    let config = check::load(&judging.config)?;
    let recording = unblame_record::load(&judging.recording)
        .map_err(|error| format!("{}: {error}", judging.recording.display()))?;
    fits(&recording, &config).map_err(|error| {
        format!(
            "{} does not fit {}: {error}",
            judging.recording.display(),
            judging.config.display()
        )
    })?;
    let changes = config.changes();
    if changes.is_empty() {
        return Err(format!(
            "{}: no service has an `old` command, so there is no change to test. \
             Add the command that starts the version from before the change.",
            judging.config.display()
        ));
    }
    let guard = Guard::start().map_err(|error| {
        format!("could not start the guard, which stops the services if unblame is killed: {error}")
    })?;

    let mut copies = 0;
    let report = unblame_judge::judge_with_timeout(
        &recording,
        &config.entry,
        &changes,
        judging.replays,
        config.timeout,
        |undone: &[&&str]| {
            copies += 1;
            let undone: Vec<&str> = undone.iter().map(|service| **service).collect();
            let what = match undone[..] {
                [] => "the new version of every service".to_owned(),
                [service] => format!("the old version of {service}"),
                _ => format!("the old versions of {}", list(&undone)),
            };
            tell(format_args!("Copy {copies}: {what}"));
            start(&config, &undone, &guard).map_err(|error| {
                let untested = match undone[..] {
                    [] => None,
                    [_] => Some("that change cannot be tested"),
                    _ => Some("they cannot be tested together"),
                };
                if let Some(untested) = untested {
                    tell(format_args!(
                        "  It did not start, so {untested}: {}",
                        error.replace('\n', "\n  ")
                    ));
                }
                io::Error::other(format!("could not start {what}: {error}"))
            })
        },
    )
    .map_err(|error| error.to_string())?;
    let slow = report
        .timed_out
        .then(|| crate::record::too_slow("In the replays, some requests", config.timeout));
    if judging.json {
        // Only the JSON goes to the normal output, so a script can read it
        // whole. The note about the timeout is in `timed_out` too.
        say(crate::json::report(&report));
        if let Some(slow) = slow {
            tell(slow);
        }
    } else {
        say("Undoing the change to one service at a time");
        say(&report);
        if let Some(slow) = slow {
            say(slow);
        }
    }
    Ok(report.found())
}

/// Starts a copy with the services in `undone` on their old version, and
/// the other services on their new one. Returns the address of the entry,
/// and the copy.
fn start<'g>(
    config: &Config,
    undone: &[&str],
    guard: &'g Guard,
) -> Result<(std::net::SocketAddr, Copy<'g>), String> {
    let mut entry = None;
    let copy = Copy::start(config, versions(undone), guard, &mut |name, address, _| {
        if name == config.entry {
            entry = Some(address);
        }
    })
    .map_err(|error| error.to_string())?;
    let entry = entry.ok_or_else(|| format!("`{}` did not start", config.entry))?;
    Ok((entry, copy))
}

/// Picks the old version of the services in `undone`, and the new version
/// of every other service.
fn versions<'u>(undone: &'u [&str]) -> impl Fn(&Service) -> &Command + 'u {
    move |service| match &service.old {
        Some(old) if undone.contains(&service.name.as_str()) => old,
        _ => &service.new,
    }
}

/// Names as a list for people: `a`, `a and b`, `a, b and c`.
fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Checks that the recording was made of the services in the config file,
/// and that it has a failure to find the cause of.
fn fits(recording: &[Exchange], config: &Config) -> Result<(), String> {
    let known: BTreeSet<&str> = config
        .services
        .iter()
        .map(|service| service.name.as_str())
        .collect();
    let unknown: BTreeSet<&str> = recording
        .iter()
        .map(|exchange| exchange.service.as_str())
        .filter(|name| !known.contains(name))
        .collect();
    if !unknown.is_empty() {
        let names: Vec<String> = unknown.iter().map(|name| format!("`{name}`")).collect();
        return Err(format!(
            "the recording has traffic of {}, which the config file does not list. \
             Use the config file that the recording was made with.",
            names.join(", ")
        ));
    }
    let entry = &config.entry;
    let requests: Vec<&Exchange> = recording
        .iter()
        .filter(|exchange| exchange.service == *entry)
        .collect();
    if requests.is_empty() {
        return Err(format!(
            "the recording has no request to `{entry}`, which the config file names as the entry. \
             Check `entry`, or record again."
        ));
    }
    if !requests
        .iter()
        .any(|exchange| unblame_replay::failed(&exchange.reply))
    {
        return Err(format!(
            "no request to `{entry}` failed in the recording, so there is no failure to find the cause of. \
             Record while the failure happens."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use unblame_http::{Request, Response};

    fn parse_words(args: &[&str]) -> Result<Option<Judging>, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&args)
    }

    fn judging(config: &str, recording: &str, replays: usize) -> Judging {
        Judging {
            config: config.into(),
            recording: recording.into(),
            replays,
            json: false,
        }
    }

    #[test]
    fn reads_the_command_line() {
        let default = unblame_judge::DEFAULT_TIMES;
        assert_eq!(
            parse_words(&["a.unblame"]),
            Ok(Some(judging("unblame.conf", "a.unblame", default)))
        );
        assert_eq!(
            parse_words(&["--replays", "5", "-c", "x.conf", "a b"]),
            Ok(Some(judging("x.conf", "a b", 5)))
        );
        assert_eq!(
            parse_words(&["a", "--config", "x", "--replays", "1"]),
            Ok(Some(judging("x", "a", 1)))
        );
        let json = parse_words(&["--json", "a"]).unwrap().unwrap();
        assert!(json.json);
        assert!(!parse_words(&["a"]).unwrap().unwrap().json);
        assert_eq!(parse_words(&["a", "--help"]), Ok(None));
        assert_eq!(parse_words(&["-h"]), Ok(None));
    }

    #[test]
    fn a_wrong_command_line_is_an_error() {
        for (args, error) in [
            (&[][..], "judge needs the file of a recording"),
            (&["a", "b"], "judge takes one recording"),
            (&["a", "--config"], "--config needs a file name"),
            (&["a", "-c", "x", "-c", "y"], "--config is given twice"),
            (&["a", "--replays"], "--replays needs a number"),
            (&["a", "--replays", "0"], "from 1 to 100, not `0`"),
            (&["a", "--replays", "101"], "not `101`"),
            (&["a", "--replays", "two"], "not `two`"),
            (&["a", "--replays", "-1"], "not `-1`"),
            (&["a", "--replays", "2", "--replays", "2"], "given twice"),
            (&["a", "--json", "--json"], "--json is given twice"),
            (&["a", "--wait", "3"], "unknown option `--wait` for judge"),
        ] {
            let found = parse_words(args).unwrap_err();
            assert!(found.contains(error), "{args:?}: {found}");
        }
    }

    fn exchange(service: &str, status: Option<u16>) -> Exchange {
        Exchange {
            service: service.to_owned(),
            start: 0,
            end: 1,
            request: Request::new("GET", "/"),
            reply: status.map_or_else(
                || Err("closed".to_owned()),
                |status| Ok(Response::new(status, "")),
            ),
        }
    }

    fn config() -> Config {
        let text = "entry = shop\n[stock]\nnew = s {port}\nold = s {port}\n[shop]\nnew = s {port} {stock}\n";
        crate::config::parse(text, Path::new("/")).unwrap()
    }

    #[test]
    fn a_recording_fits_only_the_services_it_was_made_of() {
        let config = config();
        let good = [exchange("stock", Some(200)), exchange("shop", Some(502))];
        assert_eq!(fits(&good, &config), Ok(()));
        // No reply is a failure too.
        assert_eq!(fits(&[exchange("shop", None)], &config), Ok(()));

        let error = fits(
            &[
                exchange("shop", Some(502)),
                exchange("bank", Some(200)),
                exchange("mail", Some(200)),
                exchange("bank", Some(200)),
            ],
            &config,
        )
        .unwrap_err();
        assert!(
            error.starts_with("the recording has traffic of `bank`, `mail`, which"),
            "{error}"
        );

        let error = fits(&[exchange("stock", Some(502))], &config).unwrap_err();
        assert!(
            error.contains("no request to `shop`, which the config file names as the entry"),
            "{error}"
        );
        let error = fits(&[], &config).unwrap_err();
        assert!(error.contains("no request to `shop`"), "{error}");

        let error = fits(
            &[
                exchange("shop", Some(200)),
                exchange("shop", Some(404)),
                exchange("stock", Some(503)),
            ],
            &config,
        )
        .unwrap_err();
        assert!(error.starts_with("no request to `shop` failed"), "{error}");
    }
}
