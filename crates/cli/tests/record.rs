//! Runs `unblame record` like a user would.
//!
//! The service in most tests is an HTTP server inside the test. Its config
//! file says `address = printed`, and a small shell command prints the
//! server's address, so unblame takes the server as the service. Every
//! process that a test starts gets a mark in its environment, so the test
//! can find any that are left.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::ops::{Deref, DerefMut};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use unblame_http::{Request, Response};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// A folder of the test's own, with the config file and a temporary folder
/// for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new(name: &str) -> Self {
        let mark = format!("record-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        Self { dir, mark }
    }

    /// Writes a config file with one service, `a`, that is the HTTP server
    /// at `server`.
    fn config(&self, server: SocketAddr) -> PathBuf {
        let path = self.dir.join("unblame.conf");
        let text = format!(
            "entry = a\n[a]\nnew = sh -c 'echo {server}; exec sleep 600'\naddress = printed\n"
        );
        fs::write(&path, text).unwrap();
        path
    }

    fn recording(&self) -> PathBuf {
        self.dir.join("a.unblame")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(UNBLAME);
        command
            .args(args)
            .current_dir(&self.dir)
            .env(MARK, &self.mark)
            .env("TMPDIR", self.dir.join("tmp"));
        command
    }

    /// The processes with this test's mark that are still running.
    fn left(&self) -> Vec<u32> {
        let wanted = format!("{MARK}={}", self.mark);
        let mut found = Vec::new();
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            // Fails for a process that has just ended. Empty for a zombie.
            let Ok(environment) = fs::read(entry.path().join("environ")) else {
                continue;
            };
            if environment
                .split(|&byte| byte == 0)
                .any(|variable| variable == wanted.as_bytes())
            {
                found.push(pid);
            }
        }
        found
    }

    /// Checks that no process and no temporary folder is left.
    fn assert_clean(&self) {
        let ok = wait_until(Duration::from_secs(15), || self.left().is_empty());
        assert!(ok, "processes left: {:?}", self.left());
        let temporary: Vec<_> = fs::read_dir(self.dir.join("tmp")).unwrap().collect();
        assert!(temporary.is_empty(), "left in tmp: {temporary:?}");
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < limit {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    done()
}

/// An HTTP server in the test. A request to `/fail` gets a 500, any other
/// request a 200 with its path.
fn server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        unblame_http::serve(&listener, |request| {
            if request.path == "/fail" {
                Response::new(500, "broken")
            } else {
                Response::new(200, format!("got {}", request.path))
            }
        })
    });
    address
}

/// The first `unblame` process. If a test fails while it runs, it is killed,
/// and then the recording process stops the services and the command too.
struct Unblame(Child);

impl Deref for Unblame {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Unblame {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Unblame {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// A running `unblame record`, once it is ready for requests.
struct Recording {
    child: Unblame,
    input: Option<ChildStdin>,
    /// Where to send requests.
    entry: SocketAddr,
    /// The output up to the address, and a thread that reads the rest.
    shown: String,
    rest: JoinHandle<String>,
    errors: JoinHandle<String>,
}

#[derive(Debug)]
struct Ended {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Recording {
    /// Starts `unblame record` and waits until it prints the address. Its
    /// input is a pipe that the test can type into.
    fn start(mut command: Command) -> Self {
        Self::start_with(command.stdin(Stdio::piped()))
    }

    /// Like [`Recording::start`], with the input that `command` has.
    fn start_with(command: &mut Command) -> Self {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let mut stderr = child.stderr.take().unwrap();
        let errors = thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut shown = String::new();
        let entry = loop {
            let mut line = String::new();
            if stdout.read_line(&mut line).unwrap() == 0 {
                let _ = child.wait();
                panic!(
                    "no address in:\n{shown}\nstderr:\n{}",
                    errors.join().unwrap()
                );
            }
            shown.push_str(&line);
            if let Some(address) = line.trim().strip_prefix("Send your requests to ") {
                break address.parse().unwrap();
            }
        };
        let rest = thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            text
        });
        Self {
            child: Unblame(child),
            input,
            entry,
            shown,
            rest,
            errors,
        }
    }

    fn send(&self, path: &str) -> Response {
        unblame_http::send(self.entry, &Request::new("GET", path)).unwrap()
    }

    fn press_enter(&mut self) {
        self.input.as_mut().unwrap().write_all(b"\n").unwrap();
    }

    /// Waits for the end, also of the recording process, which holds the
    /// output open until it is done.
    fn end(mut self) -> Ended {
        // A bug could keep unblame running, so there is a time limit. When
        // the first process is killed, the recording process stops too.
        let stopped = wait_until(Duration::from_secs(30), || {
            self.rest.is_finished() && matches!(self.child.try_wait(), Ok(Some(_)))
        });
        if !stopped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            panic!("unblame did not stop within 30 seconds");
        }
        let stdout = self.shown + &self.rest.join().unwrap();
        let stderr = self.errors.join().unwrap();
        let status = self.child.wait().unwrap();
        drop(self.input.take());
        Ended {
            status,
            stdout,
            stderr,
        }
    }
}

fn signal(target: &str, name: &str) {
    let status = Command::new("kill")
        .args(["-s", name, "--", target])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn records_until_enter_and_counts_the_failures() {
    let test = Test::new("enter");
    let config = test.config(server());
    let mut recording =
        Recording::start(test.command(&["record", "-c", config.to_str().unwrap(), "a.unblame"]));
    assert_eq!(recording.send("/one").status, 200);
    assert_eq!(recording.send("/fail").status, 500);
    assert_eq!(recording.send("/two").status, 200);
    recording.press_enter();
    let ended = recording.end();
    assert!(ended.status.success(), "{ended:?}");
    for words in [
        "1 service, customers call a.",
        "with a recorder in front of each one",
        "  a  ready at ",
        "Keep it private",
        "Recording. Press Enter to stop.",
        "Recorded 3 requests in a.unblame.",
        "1 of the 3 requests to a failed.",
    ] {
        assert!(ended.stdout.contains(words), "no {words:?} in {ended:?}");
    }
    assert_eq!(ended.stderr, "");
    let exchanges = unblame_record::load(&test.recording()).unwrap();
    let paths: Vec<_> = exchanges.iter().map(|e| e.request.path.as_str()).collect();
    assert_eq!(paths, ["/one", "/fail", "/two"]);
    assert!(exchanges.iter().all(|e| e.service == "a"));
    assert_eq!(exchanges[1].reply.as_ref().unwrap().status, 500);
    test.assert_clean();
}

#[test]
fn the_result_says_when_there_is_nothing_to_test() {
    let test = Test::new("nothing");
    let config = test.config(server());
    let args = ["record", "-c", config.to_str().unwrap(), "a.unblame"];
    let mut recording = Recording::start(test.command(&args));
    recording.send("/one");
    recording.send("/two");
    recording.press_enter();
    let ended = recording.end();
    assert!(ended.status.success(), "{ended:?}");
    assert!(
        ended.stdout.contains(
            "None of the 2 requests to a failed, so there is nothing to test. Record again while the failure happens."
        ),
        "{ended:?}"
    );

    fs::remove_file(test.recording()).unwrap();
    let mut recording = Recording::start(test.command(&args));
    recording.press_enter();
    let ended = recording.end();
    assert!(ended.status.success(), "{ended:?}");
    assert!(
        ended.stdout.contains("Recorded 0 requests in a.unblame.")
            && ended
                .stdout
                .contains("No request reached a, so there is nothing to test."),
        "{ended:?}"
    );
    assert_eq!(unblame_record::load(&test.recording()).unwrap().len(), 0);
    test.assert_clean();
}

/// How a user or a script can stop the recording.
#[derive(Debug, Clone, Copy)]
enum Stop {
    /// Ctrl-C in a terminal: SIGINT to the whole process group in front.
    CtrlC,
    /// SIGTERM to unblame, as `kill` or a script sends it.
    Term,
    /// SIGKILL to unblame.
    Kill,
}

#[test]
fn ctrl_c_and_signals_still_give_a_complete_recording() {
    for stop in [Stop::CtrlC, Stop::Term, Stop::Kill] {
        let test = Test::new(&format!("{stop:?}").to_lowercase());
        let config = test.config(server());
        let mut command = test.command(&["record", "-c", config.to_str().unwrap(), "a.unblame"]);
        // Like a terminal, which puts each command in a group of its own.
        command.process_group(0);
        let recording = Recording::start(command);
        recording.send("/one");
        recording.send("/fail");
        let pid = recording.child.id().to_string();
        match stop {
            Stop::CtrlC => signal(&format!("-{pid}"), "INT"),
            Stop::Term => signal(&pid, "TERM"),
            Stop::Kill => signal(&pid, "KILL"),
        }
        let ended = recording.end();
        assert!(!ended.status.success(), "{stop:?}: {ended:?}");
        for words in [
            "unblame was stopped, so the recording ends here.",
            "Recorded 2 requests in a.unblame.",
            "1 of the 2 requests to a failed.",
        ] {
            assert!(
                ended.stdout.contains(words),
                "{stop:?}: no {words:?} in {ended:?}"
            );
        }
        let exchanges = unblame_record::load(&test.recording())
            .unwrap_or_else(|error| panic!("{stop:?}: {error}"));
        assert_eq!(exchanges.len(), 2, "{stop:?}");
        test.assert_clean();
    }
}

#[test]
fn the_end_of_the_input_does_not_stop_the_recording() {
    // Like `unblame record a.unblame &` in a script, which has no input.
    let test = Test::new("no-input");
    let config = test.config(server());
    let mut command = test.command(&["record", "-c", config.to_str().unwrap(), "a.unblame"]);
    let mut recording = Recording::start_with(command.stdin(Stdio::null()));
    recording.send("/one");
    thread::sleep(Duration::from_millis(300));
    assert!(recording.child.try_wait().unwrap().is_none(), "it stopped");
    recording.send("/two");
    signal(&recording.child.id().to_string(), "TERM");
    let ended = recording.end();
    assert!(
        ended.stdout.contains("Recorded 2 requests in a.unblame."),
        "{ended:?}"
    );
    assert_eq!(unblame_record::load(&test.recording()).unwrap().len(), 2);
    test.assert_clean();
}

#[test]
fn a_command_sends_the_requests_and_the_recording_stops_when_it_ends() {
    let test = Test::new("command");
    let config = test.config(server());
    // The command tells the test where to send, and waits until the test
    // is done. Then it ends with a code of its own.
    let script =
        "echo \"$UNBLAME_ENTRY\" > entry.txt; while [ ! -e done ]; do sleep 0.05; done; exit 3";
    let recording = Recording::start(test.command(&[
        "record",
        "-c",
        config.to_str().unwrap(),
        "a.unblame",
        "--",
        "sh",
        "-c",
        script,
    ]));
    let file = test.dir.join("entry.txt");
    assert!(wait_until(Duration::from_secs(10), || {
        fs::read_to_string(&file).is_ok_and(|text| text.ends_with('\n'))
    }));
    let told = fs::read_to_string(&file).unwrap();
    let entry = recording.entry;
    assert_eq!(told.trim(), entry.to_string());
    recording.send("/fail");
    recording.send("/one");
    fs::write(test.dir.join("done"), "").unwrap();
    let ended = recording.end();
    assert!(ended.status.success(), "{ended:?}");
    for words in [
        &format!("Running sh with UNBLAME_ENTRY={entry}. The recording stops when it ends."),
        "The command ended (exit status: 3).",
        "Recorded 2 requests in a.unblame.",
        "1 of the 2 requests to a failed.",
    ] {
        assert!(ended.stdout.contains(words), "no {words:?} in {ended:?}");
    }
    assert_eq!(unblame_record::load(&test.recording()).unwrap().len(), 2);
    test.assert_clean();
}

#[test]
fn stopping_unblame_also_stops_the_command() {
    let test = Test::new("command-term");
    let config = test.config(server());
    let recording = Recording::start(test.command(&[
        "record",
        "-c",
        config.to_str().unwrap(),
        "a.unblame",
        "--",
        "sh",
        "-c",
        "echo started > started; exec sleep 600",
    ]));
    assert!(wait_until(Duration::from_secs(10), || test
        .dir
        .join("started")
        .exists()));
    recording.send("/one");
    // Only unblame gets the signal, not the command.
    signal(&recording.child.id().to_string(), "TERM");
    let ended = recording.end();
    assert!(
        ended
            .stdout
            .contains("unblame was stopped, so the recording ends here."),
        "{ended:?}"
    );
    assert_eq!(unblame_record::load(&test.recording()).unwrap().len(), 1);
    // The command has the test's mark, so it would be found here.
    test.assert_clean();
}

#[test]
fn ctrl_c_also_stops_the_command() {
    let test = Test::new("command-ctrl-c");
    let config = test.config(server());
    let mut command = test.command(&[
        "record",
        "-c",
        config.to_str().unwrap(),
        "a.unblame",
        "--",
        "sh",
        "-c",
        "ps -o pgid= -p $$ > group.txt; echo started > started; exec sleep 600",
    ]);
    command.process_group(0);
    let recording = Recording::start(command);
    assert!(wait_until(Duration::from_secs(10), || test
        .dir
        .join("started")
        .exists()));
    // The command runs in the group of unblame, as if the user had started
    // it there, so Ctrl-C reaches it too.
    let group = fs::read_to_string(test.dir.join("group.txt")).unwrap();
    assert_eq!(group.trim(), recording.child.id().to_string());
    recording.send("/one");
    signal(&format!("-{}", recording.child.id()), "INT");
    let ended = recording.end();
    // Ctrl-C stops both unblame and the command. Either can be noticed
    // first, and both end the recording in the same way.
    assert!(
        ended
            .stdout
            .contains("unblame was stopped, so the recording ends here.")
            || ended
                .stdout
                .contains("The command ended (signal: 2 (SIGINT))."),
        "{ended:?}"
    );
    assert!(
        ended.stdout.contains("Recorded 1 request in a.unblame."),
        "{ended:?}"
    );
    assert_eq!(unblame_record::load(&test.recording()).unwrap().len(), 1);
    test.assert_clean();
}

#[test]
fn an_existing_recording_is_never_overwritten() {
    let test = Test::new("exists");
    let config = test.dir.join("unblame.conf");
    // The service would leave a file if it started.
    fs::write(
        &config,
        "entry = a\n[a]\nnew = sh -c 'echo started > started; exec sleep 600' {port}\n",
    )
    .unwrap();
    fs::write(test.recording(), "an old recording").unwrap();
    let output = test
        .command(&["record", "a.unblame"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error: a.unblame already exists. unblame never writes over a recording"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(test.recording()).unwrap(),
        "an old recording"
    );
    assert!(!test.dir.join("started").exists(), "a service was started");
    test.assert_clean();
}

#[test]
fn a_failed_start_leaves_no_recording() {
    let test = Test::new("failed");
    // A service that does not start.
    let config = test.dir.join("unblame.conf");
    fs::write(
        &config,
        "entry = a\n[a]\nnew = sh -c 'echo no database >&2; exit 3' sh {port}\n",
    )
    .unwrap();
    let output = test
        .command(&["record", "a.unblame"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("`a` stopped before it was ready (exit status: 3).")
            && stderr.contains("| no database"),
        "{stderr}"
    );
    assert!(!test.recording().exists());
    test.assert_clean();

    // A command that cannot run.
    let config = test.config(server());
    let output = test
        .command(&[
            "record",
            "-c",
            config.to_str().unwrap(),
            "a.unblame",
            "--",
            "./no-such-program",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error: could not run `./no-such-program`"),
        "{stderr}"
    );
    assert!(!test.recording().exists());
    test.assert_clean();
}

#[test]
fn a_wrong_command_line_is_an_error() {
    let test = Test::new("usage");
    for (args, words) in [
        (&["record"][..], "record needs the name of a new file"),
        (&["record", "a", "b"], "record takes one file name"),
        (
            &["record", "a", "--"],
            "`--` must be followed by the command",
        ),
    ] {
        let output = test.command(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(words), "{args:?}: {stderr}");
    }
    let help = test.command(&["record", "--help"]).output().unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("unblame record [--config <file>]"));
    test.assert_clean();
}

/// The demo program, built next to unblame.
fn demo() -> PathBuf {
    let demo = Path::new(UNBLAME).with_file_name("unblame-demo");
    assert!(
        demo.exists(),
        "{} is missing. Build it with `cargo build -p unblame-demo`.",
        demo.display()
    );
    demo
}

#[test]
fn records_the_demo_shop_like_the_demo_does() {
    let test = Test::new("demo");
    let demo = demo();
    // The demo's own recording of the orders after the updates.
    let theirs = test.dir.join("theirs.unblame");
    let output = Command::new(&demo)
        .args(["record", theirs.to_str().unwrap()])
        .current_dir(&test.dir)
        .env(MARK, &test.mark)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let theirs = unblame_record::load(&theirs).unwrap();

    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders = vec![demo.parent().unwrap().to_owned()];
    folders.extend(std::env::split_paths(&path));
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("demo.conf");
    let mut command = test.command(&["record", "-c", config.to_str().unwrap(), "ours.unblame"]);
    command.env("PATH", std::env::join_paths(folders).unwrap());
    let mut recording = Recording::start(command);
    // The customers send the same orders as in the demo.
    for exchange in theirs.iter().filter(|e| e.service == "shop") {
        let reply = unblame_http::send(recording.entry, &exchange.request).unwrap();
        let recorded = exchange.reply.as_ref().unwrap();
        assert_eq!(
            (reply.status, &reply.body),
            (recorded.status, &recorded.body)
        );
    }
    recording.press_enter();
    let ended = recording.end();
    assert!(ended.status.success(), "{ended:?}");
    assert!(
        ended
            .stdout
            .contains("Recorded 20 requests in ours.unblame.")
            && ended.stdout.contains("2 of the 6 requests to shop failed."),
        "{ended:?}"
    );

    let ours = unblame_record::load(&test.dir.join("ours.unblame")).unwrap();
    assert_eq!(ours.len(), theirs.len());
    for (ours, theirs) in ours.iter().zip(&theirs) {
        assert_eq!(ours.service, theirs.service);
        assert_eq!(same_request(&ours.request), same_request(&theirs.request));
        let (ours, theirs) = (ours.reply.as_ref().unwrap(), theirs.reply.as_ref().unwrap());
        assert_eq!((ours.status, &ours.body), (theirs.status, &theirs.body));
    }
    test.assert_clean();
}

/// A request without its `host` header, which holds an address that differs
/// from run to run.
fn same_request(request: &Request) -> (&str, &str, Vec<&(String, String)>, &[u8]) {
    let headers = request
        .headers
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("host"))
        .collect();
    (&request.method, &request.path, headers, &request.body)
}
