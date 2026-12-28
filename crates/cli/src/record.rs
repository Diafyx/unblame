//! `unblame record`: starts the new version of every service, with a recorder
//! in front of each one, and saves their traffic to a file.
//!
//! The recording must be complete however the user stops it: with Enter,
//! with Ctrl-C, or with a signal from a script. A Rust program cannot catch
//! Ctrl-C without unsafe code, so the work runs in a second unblame process,
//! the recording process, in a process group of its own:
//!
//! ```text
//! unblame record          gets Ctrl-C, passes on what the user types
//!   | pipe
//!   v
//! recording process       starts the services, records, finishes the file
//! ```
//!
//! Ctrl-C stops only the first process. When it ends, in any way, the system
//! closes the pipe. The recording process then finishes the file, stops the
//! services and prints the result. Only if the recording process itself is
//! killed is the file cut off. Then the guard still stops the services.

use crate::check;
use crate::copy::{self, Copy};
use crate::guard::Guard;
use crate::say;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead};
use std::net::SocketAddr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;
use unblame_record::Recorder;

/// The hidden command that runs the recording process. It is not in the
/// help text.
pub const WORKER: &str = "internal-record";

/// The variable that tells the command where to send its requests.
pub const ENTRY_VARIABLE: &str = "UNBLAME_ENTRY";

/// What `unblame record` was asked to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Args {
    pub config: PathBuf,
    /// The new file for the recording.
    pub recording: PathBuf,
    /// The command that sends the requests. Empty if the user sends them.
    pub command: Vec<OsString>,
    /// Set in the recording process: the process group of the first
    /// process. The command runs in that group, so that Ctrl-C reaches it.
    pub group: Option<i32>,
}

/// Reads the arguments after `record`. `None` means the help was asked for.
pub fn parse(args: &[OsString]) -> Result<Option<Args>, String> {
    let mut config = None;
    let mut recording = None;
    let mut command = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str() {
            Some("--") => {
                command = rest.by_ref().cloned().collect();
                if command.is_empty() {
                    return Err(
                        "`--` must be followed by the command that sends the requests".to_owned(),
                    );
                }
            }
            Some("-h" | "--help") => return Ok(None),
            Some("-c" | "--config") => {
                let Some(path) = rest.next() else {
                    return Err("--config needs a file name".to_owned());
                };
                if config.replace(PathBuf::from(path)).is_some() {
                    return Err("--config is given twice".to_owned());
                }
            }
            Some(text) if text.starts_with('-') => {
                return Err(format!("unknown option `{text}` for record"));
            }
            _ => {
                if recording.replace(PathBuf::from(arg)).is_some() {
                    return Err("record takes one file name for the recording".to_owned());
                }
            }
        }
    }
    let Some(recording) = recording else {
        return Err(
            "record needs the name of a new file for the recording, like `unblame record shop.unblame`"
                .to_owned(),
        );
    };
    Ok(Some(Args {
        config: config.unwrap_or_else(|| PathBuf::from(crate::config::DEFAULT_FILE)),
        recording,
        command,
        group: None,
    }))
}

/// Reads the arguments of the recording process: the process group, then
/// the same arguments as `record`.
pub fn parse_worker(args: &[OsString]) -> Result<Args, String> {
    let wrong = || "wrong arguments for the recording process".to_owned();
    let (group, rest) = args.split_first().ok_or_else(wrong)?;
    let group = group
        .to_str()
        .and_then(|text| text.parse().ok())
        .filter(|&group: &i32| group > 0)
        .ok_or_else(wrong)?;
    let mut args = parse(rest)?.ok_or_else(wrong)?;
    args.group = Some(group);
    Ok(args)
}

/// Runs `unblame record`.
pub fn run(args: &Args) -> Result<(), String> {
    match args.group {
        None => start_worker(args),
        Some(group) => record(args, group),
    }
}

/// Starts the recording process, passes on what the user types, and ends
/// with its exit code.
fn start_worker(args: &Args) -> Result<(), String> {
    let group = own_group()
        .map_err(|error| format!("could not read the process group of unblame: {error}"))?;
    let program = std::env::current_exe()
        .map_err(|error| format!("could not find the unblame program: {error}"))?;
    let mut command = Command::new(program);
    command
        .arg(WORKER)
        .arg(group.to_string())
        .arg("--config")
        .arg(&args.config)
        .arg(&args.recording);
    if !args.command.is_empty() {
        command.arg("--").args(&args.command);
    }
    let mut worker = command
        .stdin(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("could not start the recording process: {error}"))?;
    // The pipe stays open until this process ends, because its end tells the
    // recording process to stop. So the end of our own input must not close
    // it, and the thread only writes through a shared handle.
    let pipe = Arc::new(worker.stdin.take().expect("the input is piped"));
    let relay = Arc::clone(&pipe);
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut &*relay);
    });
    let status = worker
        .wait()
        .map_err(|error| format!("lost the recording process: {error}"))?;
    match status.code() {
        // The recording process has printed the result or the error.
        Some(code) => process::exit(code),
        None => Err(format!(
            "the recording process was stopped ({status}), so the recording may be cut off"
        )),
    }
}

/// The process group of this process, from `/proc/self/stat`.
fn own_group() -> io::Result<i32> {
    let stat = fs::read_to_string("/proc/self/stat")?;
    // The program name comes in brackets and can hold spaces, so the fields
    // are counted from the last `)`: state, parent, group.
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(2)?.parse().ok())
        .ok_or_else(|| io::Error::other("/proc/self/stat has an unknown layout"))
}

/// What the first process tells the recording process.
#[derive(Debug, PartialEq, Eq)]
enum Signal {
    /// The user pressed Enter.
    Enter,
    /// The first process has ended.
    Gone,
}

/// Why the recording stopped.
enum Stopped {
    Enter,
    Gone,
    CommandEnded(ExitStatus),
}

/// The recording process.
fn record(args: &Args, group: i32) -> Result<(), String> {
    let signals = watch_input();
    let config = check::load(&args.config)?;
    let guard = Guard::start().map_err(|error| {
        format!("could not start the guard, which stops the services if unblame is killed: {error}")
    })?;
    let recording = Recording::create(&args.recording, config.timeout)?;
    say(format!(
        "Read {}: {}, customers call {}.",
        args.config.display(),
        plural(config.services.len(), "service"),
        config.entry
    ));
    let not_http = |name: &str| {
        config
            .services
            .iter()
            .any(|service| service.name == name && !service.http)
    };
    if config.services.iter().all(|service| service.http) {
        say("Starting the new version of every service, with a recorder in front of each one:");
    } else {
        say(
            "Starting the new version of every service, with a recorder in front of each one that speaks HTTP:",
        );
    }
    let width = config
        .services
        .iter()
        .map(|service| service.name.len())
        .max()
        .unwrap_or(0);
    let mut entry = None;
    let mut copy = Copy::start_behind(
        &config,
        copy::new_versions,
        &guard,
        &mut |name, address, took| {
            let note = if not_http(name) {
                ", not recorded (http = no)"
            } else {
                ""
            };
            say(format!(
                "  {name:width$}  ready at {address} after {:.1} s{note}",
                took.as_secs_f64()
            ));
        },
        &mut |name, address| {
            // The others call it directly, so none of its traffic is
            // recorded. It is never the entry: the config file says so.
            if not_http(name) {
                return Ok(address);
            }
            let front = recording.recorder().watch(name, address)?;
            if name == config.entry {
                entry = Some(front);
            }
            Ok(front)
        },
    )
    .map_err(|error| error.to_string())?;
    let entry = entry.expect("the entry is one of the services");
    say(
        "The recording holds everything the services send, with any passwords and personal data. Keep it private, and do not record real customers.",
    );
    say(format!("Send your requests to {entry}"));

    let stopped = if args.command.is_empty() {
        say("Recording. Press Enter to stop.");
        wait_for_enter(&signals)
    } else {
        let mut command = run_command(&args.command, entry, group)?;
        let stopped = wait_for_command(&mut command, &signals);
        if matches!(stopped, Stopped::Gone) {
            // unblame was stopped, but the command still runs.
            let _ = command.kill();
            let _ = command.wait();
        }
        stopped
    };
    let refused = recording.recorder().refused();
    // Finished before the services stop, so that a request cut off by the
    // stop is not recorded as a failure.
    let recorded = recording.finish()?;
    let ended = copy.stop();
    drop(copy);
    match stopped {
        Stopped::Enter => {}
        Stopped::Gone => say("unblame was stopped, so the recording ends here."),
        Stopped::CommandEnded(status) => say(format!("The command ended ({status}).")),
    }
    for (name, status, output) in ended {
        say(format!(
            "Note: `{name}` stopped by itself during the recording ({status}). Requests to it after that failed.{}",
            copy::show_output(&output)
        ));
    }
    if refused > 0 {
        say(over_memory(refused));
    }
    summary(&args.recording, recorded, &config.entry, config.timeout)
}

/// Reads the input from the first process in a thread of its own.
fn watch_input() -> Receiver<Signal> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            let signal = match input.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => Signal::Gone,
                Ok(_) => Signal::Enter,
            };
            let gone = signal == Signal::Gone;
            if sender.send(signal).is_err() || gone {
                break;
            }
        }
    });
    receiver
}

fn wait_for_enter(signals: &Receiver<Signal>) -> Stopped {
    match signals.recv() {
        Ok(Signal::Enter) => Stopped::Enter,
        Ok(Signal::Gone) | Err(_) => Stopped::Gone,
    }
}

/// Starts the command that sends the requests. It runs in the process group
/// of the first process, like any program the user starts there.
fn run_command(command: &[OsString], entry: SocketAddr, group: i32) -> Result<Child, String> {
    let (program, args) = command.split_first().expect("the command is not empty");
    say(format!(
        "Running {} with {ENTRY_VARIABLE}={entry}. The recording stops when it ends.",
        program.to_string_lossy()
    ));
    Command::new(program)
        .args(args)
        .env(ENTRY_VARIABLE, entry.to_string())
        .stdin(Stdio::null())
        .process_group(group)
        .spawn()
        .map_err(|error| format!("could not run `{}`: {error}", program.to_string_lossy()))
}

fn wait_for_command(command: &mut Child, signals: &Receiver<Signal>) -> Stopped {
    loop {
        if let Ok(Some(status)) = command.try_wait() {
            return Stopped::CommandEnded(status);
        }
        match signals.try_recv() {
            // The user can only stop the command with Ctrl-C.
            Ok(Signal::Enter) | Err(TryRecvError::Empty) => {}
            Ok(Signal::Gone) | Err(TryRecvError::Disconnected) => return Stopped::Gone,
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Prints how many requests were recorded, how many failed, and how many of
/// them got no reply in time.
fn summary(path: &Path, recorded: u64, entry: &str, timeout: Duration) -> Result<(), String> {
    let exchanges = unblame_record::load(path)
        .map_err(|error| format!("could not read back {}: {error}", path.display()))?;
    let customers: Vec<_> = exchanges
        .iter()
        .filter(|exchange| exchange.service == entry)
        .collect();
    let failed = customers
        .iter()
        .filter(|exchange| unblame_replay::failed(&exchange.reply))
        .count();
    say(format!(
        "Recorded {} in {}.",
        plural(usize::try_from(recorded).unwrap_or(usize::MAX), "request"),
        path.display()
    ));
    say(failures(entry, customers.len(), failed));
    let late = exchanges
        .iter()
        .filter(|exchange| unblame_record::timed_out(&exchange.reply))
        .count();
    if late > 0 {
        say(too_slow(&plural(late, "request"), timeout));
    }
    Ok(())
}

/// Says that `what` got no reply in time, and how to give services more time.
pub fn too_slow(what: &str, timeout: Duration) -> String {
    let seconds = usize::try_from(timeout.as_secs()).unwrap_or(usize::MAX);
    format!(
        "{what} got no reply, because a service sent nothing for {}. If a service is only slow, raise `timeout` in the config file.",
        plural(seconds, "second")
    )
}

/// Says what happened to the messages that did not fit in memory.
fn over_memory(refused: u64) -> String {
    format!(
        "Note: {} did not fit in the {} GiB that unblame keeps for the messages under way. A request that did not fit got 503 and is not in the recording. A reply that did not fit is recorded as no reply.",
        plural(usize::try_from(refused).unwrap_or(usize::MAX), "message"),
        unblame_record::MAX_MEMORY >> 30
    )
}

/// Says how many of the requests from customers failed.
fn failures(entry: &str, sent: usize, failed: usize) -> String {
    let nothing = "so there is nothing to test. Record again while the failure happens.";
    match (sent, failed) {
        (0, _) => format!(
            "No request reached {entry}, so there is nothing to test. Send requests to the address above while unblame records."
        ),
        (1, 0) => format!("The one request to {entry} did not fail, {nothing}"),
        (_, 0) => format!("None of the {sent} requests to {entry} failed, {nothing}"),
        (1, _) => format!("The one request to {entry} failed."),
        _ => format!("{failed} of the {sent} requests to {entry} failed."),
    }
}

/// A new recording file. It is removed again if it is dropped before it is
/// finished, so that a failed start leaves no file in the way.
struct Recording<'a> {
    path: &'a Path,
    recorder: Option<Recorder>,
}

impl<'a> Recording<'a> {
    fn create(path: &'a Path, timeout: Duration) -> Result<Self, String> {
        match Recorder::create(path) {
            Ok(recorder) => Ok(Self {
                path,
                recorder: Some(recorder.with_timeout(timeout)),
            }),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(format!(
                "{} already exists. unblame never writes over a recording: choose a new name.",
                path.display()
            )),
            Err(error) => Err(format!("could not create {}: {error}", path.display())),
        }
    }

    fn recorder(&self) -> &Recorder {
        self.recorder.as_ref().expect("not finished yet")
    }

    /// Ends the file, and returns how many exchanges it holds.
    fn finish(mut self) -> Result<u64, String> {
        let recorder = self.recorder.take().expect("not finished yet");
        recorder.finish().map_err(|error| {
            format!(
                "the recording in {} is cut off: {error}",
                self.path.display()
            )
        })
    }
}

impl Drop for Recording<'_> {
    fn drop(&mut self) {
        if self.recorder.take().is_some() {
            // Only this run made the file, and it holds nothing of use.
            let _ = fs::remove_file(self.path);
        }
    }
}

fn plural(n: usize, thing: &str) -> String {
    if n == 1 {
        format!("1 {thing}")
    } else {
        format!("{n} {thing}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Option<Args>, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&args)
    }

    fn args(config: &str, recording: &str, command: &[&str]) -> Args {
        Args {
            config: config.into(),
            recording: recording.into(),
            command: command.iter().map(OsString::from).collect(),
            group: None,
        }
    }

    #[test]
    fn reads_the_arguments() {
        assert_eq!(
            parse_strs(&["a.unblame"]),
            Ok(Some(args("unblame.conf", "a.unblame", &[])))
        );
        assert_eq!(
            parse_strs(&["-c", "x.conf", "a.unblame"]),
            Ok(Some(args("x.conf", "a.unblame", &[])))
        );
        assert_eq!(
            parse_strs(&[
                "a.unblame",
                "--config",
                "x.conf",
                "--",
                "./send",
                "-c",
                "--"
            ]),
            Ok(Some(args("x.conf", "a.unblame", &["./send", "-c", "--"])))
        );
        assert_eq!(parse_strs(&["a.unblame", "--help"]), Ok(None));
        assert_eq!(parse_strs(&["-h"]), Ok(None));
    }

    #[test]
    fn wrong_arguments_are_an_error() {
        for wrong in [
            &[][..],
            &["--", "./send"],
            &["a.unblame", "--"],
            &["a.unblame", "b.unblame"],
            &["a.unblame", "-c"],
            &["a.unblame", "-c", "x", "-c", "y"],
            &["a.unblame", "--wait"],
        ] {
            assert!(parse_strs(wrong).is_err(), "accepted {wrong:?}");
        }
    }

    #[test]
    fn the_result_reads_like_english() {
        assert!(failures("shop", 0, 0).starts_with("No request reached shop, so there is nothing"));
        assert!(
            failures("shop", 1, 0)
                .starts_with("The one request to shop did not fail, so there is nothing")
        );
        assert!(
            failures("shop", 2, 0)
                .starts_with("None of the 2 requests to shop failed, so there is nothing")
        );
        assert_eq!(failures("shop", 1, 1), "The one request to shop failed.");
        assert_eq!(
            too_slow("1 request", Duration::from_secs(1)),
            "1 request got no reply, because a service sent nothing for 1 second. If a service is only slow, raise `timeout` in the config file."
        );
        assert!(too_slow("2 requests", Duration::from_secs(30)).contains("for 30 seconds."));
        assert_eq!(
            failures("shop", 6, 2),
            "2 of the 6 requests to shop failed."
        );
        assert_eq!(
            failures("shop", 6, 6),
            "6 of the 6 requests to shop failed."
        );
        assert!(over_memory(1).starts_with("Note: 1 message did not fit in the 1 GiB "));
        assert!(over_memory(2).starts_with("Note: 2 messages did not fit"));
    }

    #[test]
    fn the_recording_process_gets_the_group_first() {
        let worker: Vec<OsString> = ["42", "-c", "x.conf", "a.unblame"]
            .iter()
            .map(OsString::from)
            .collect();
        let mut expected = args("x.conf", "a.unblame", &[]);
        expected.group = Some(42);
        assert_eq!(parse_worker(&worker), Ok(expected));
        for wrong in [
            &[][..],
            &["x", "a.unblame"],
            &["0", "a.unblame"],
            &["-3", "a.unblame"],
            &["42"],
            &["42", "--help"],
        ] {
            let wrong: Vec<OsString> = wrong.iter().map(OsString::from).collect();
            assert!(parse_worker(&wrong).is_err(), "accepted {wrong:?}");
        }
    }

    #[test]
    fn finds_its_own_process_group() {
        let group = own_group().unwrap();
        let ps = Command::new("ps")
            .args(["-o", "pgid=", "-p", &process::id().to_string()])
            .output()
            .unwrap();
        let expected: i32 = String::from_utf8_lossy(&ps.stdout).trim().parse().unwrap();
        assert_eq!(group, expected);
    }

    #[test]
    fn a_recording_that_is_not_finished_is_removed() {
        let path = std::env::temp_dir().join(format!("unblame-record-unit-{}", process::id()));
        let _ = fs::remove_file(&path);
        drop(Recording::create(&path, Duration::from_secs(5)).unwrap());
        assert!(!path.exists());

        let recording = Recording::create(&path, Duration::from_secs(5)).unwrap();
        let error = Recording::create(&path, Duration::from_secs(5))
            .err()
            .unwrap();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(recording.finish(), Ok(0));
        assert_eq!(unblame_record::load(&path).unwrap().len(), 0);
        let error = Recording::create(&path, Duration::from_secs(5))
            .err()
            .unwrap();
        assert!(error.contains("never writes over"), "{error}");
        fs::remove_file(&path).unwrap();
    }
}
