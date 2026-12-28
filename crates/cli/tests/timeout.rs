//! Runs unblame on a service that is slow to answer, and on one that answers
//! with a stream of events: the `timeout` setting in the config file.
//!
//! The services are this test program, run again with a setting that makes
//! it a service:
//!
//! - [`shop`] is the entry. `/report` answers after [`DELAY`]. `/buy` fails
//!   in the new version only. `/events` starts a stream of events.
//! - [`customer`] is the command that `unblame record` runs. It asks the shop
//!   for the paths in its setting.
//!
//! Every process that a test starts gets a mark in its environment, so the
//! test can find any that are left.

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};
use unblame_http::{Hold, Request, Response};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// The port the shop listens on.
const PORT: &str = "UNBLAME_TEST_PORT";
/// `old` or `new`: the version of the shop.
const VERSION: &str = "UNBLAME_TEST_VERSION";
/// For the customer: the paths to ask for, with commas between them.
const CUSTOMER: &str = "UNBLAME_TEST_CUSTOMER";

/// How long the shop takes to answer `/report`.
const DELAY: Duration = Duration::from_secs(2);
/// More than [`DELAY`], so the report works.
const LONGER: u64 = 3;
/// Less than [`DELAY`], so the report fails.
const SHORTER: u64 = 1;

/// A folder of the test's own, with the config file and a temporary folder
/// for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new(name: &str, timeout: u64) -> Self {
        let mark = format!("timeout-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        let test = Self { dir, mark };
        test.set_timeout(timeout);
        test
    }

    fn set_timeout(&self, timeout: u64) {
        fs::write(self.dir.join("unblame.conf"), config(timeout)).unwrap();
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

    /// Runs unblame, and checks its exit code.
    fn run(&self, args: &[&str], code: i32) -> String {
        let output: Output = self.command(args).output().unwrap();
        let shown = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.status.code(),
            Some(code),
            "unblame {args:?}:\n{shown}"
        );
        shown
    }

    /// Records while the customer asks for `paths`.
    fn record(&self, paths: &str) -> String {
        let program = std::env::current_exe().unwrap();
        let setting = format!("{CUSTOMER}={paths}");
        self.run(
            &[
                "record",
                "shop.unblame",
                "--",
                "env",
                &setting,
                program.to_str().unwrap(),
                "--exact",
                "customer",
                "--quiet",
            ],
            0,
        )
    }

    /// The reply to `path` in the recording.
    fn recorded(&self, path: &str) -> Result<Response, String> {
        let exchanges = unblame_record::load(&self.dir.join("shop.unblame")).unwrap();
        let exchange = exchanges.iter().find(|e| e.request.path == path).unwrap();
        exchange.reply.clone()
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

    /// Checks that no process and no temporary folder is left. Stopping can
    /// take a moment after a kill, so this waits up to 15 seconds.
    fn assert_clean(&self) {
        let started = Instant::now();
        while !self.left().is_empty() && started.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(self.left().is_empty(), "processes left: {:?}", self.left());
        let temporary: Vec<_> = fs::read_dir(self.dir.join("tmp")).unwrap().collect();
        assert!(temporary.is_empty(), "left in tmp: {temporary:?}");
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The shop, with a change: its new version breaks `/buy`.
fn config(timeout: u64) -> String {
    let program = std::env::current_exe().unwrap();
    let shop = |version: &str| {
        format!(
            "env {PORT}={{port}} {VERSION}={version} '{}' --exact shop --quiet",
            program.display()
        )
    };
    format!(
        "entry = shop\ntimeout = {timeout}\n\n[shop]\nold = {}\nnew = {}\n",
        shop("old"),
        shop("new")
    )
}

/// Not a test of its own, but the shop for the other tests. Without its
/// settings it does nothing. It answers until its input closes.
#[test]
fn shop() {
    let (Ok(port), Ok(version)) = (std::env::var(PORT), std::env::var(VERSION)) else {
        return;
    };
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    thread::spawn(move || {
        unblame_http::serve(&listener, move |request| match request.path.as_str() {
            "/report" => {
                thread::sleep(DELAY);
                Response::new(200, "the report")
            }
            "/buy" if version == "new" => Response::new(500, "the new version breaks this"),
            "/buy" => Response::new(200, "bought"),
            "/events" => {
                Response::new(200, "data: 1\n\n").with_header("content-type", "text/event-stream")
            }
            _ => Response::new(404, "no such page"),
        })
    });
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
}

/// Not a test of its own, but the customer that `unblame record` runs.
#[test]
fn customer() {
    let Ok(paths) = std::env::var(CUSTOMER) else {
        return;
    };
    let entry: SocketAddr = std::env::var("UNBLAME_ENTRY").unwrap().parse().unwrap();
    for path in paths.split(',') {
        // A customer that waits longer than any timeout in these tests, as
        // the customers of a slow service must.
        let request = Request::new("GET", path);
        let long = Duration::from_secs(60);
        unblame_http::send_with(entry, &request, long, &mut Hold::default()).unwrap();
    }
}

#[test]
fn a_slow_service_works_with_a_higher_timeout() {
    let test = Test::new("higher", LONGER);
    let recorded = test.record("/report,/buy");
    assert!(
        recorded.contains("1 of the 2 requests to shop failed."),
        "{recorded}"
    );
    assert!(!recorded.contains("got no reply"), "{recorded}");
    assert_eq!(
        test.recorded("/report"),
        Ok(Response::new(200, "the report"))
    );
    test.assert_clean();

    let judged = test.run(&["judge", "--replays", "1", "shop.unblame"], 0);
    assert!(judged.contains("The cause is shop."), "{judged}");
    assert!(!judged.contains("got no reply"), "{judged}");
    test.assert_clean();

    // The same recording, with too short a timeout: the report gets no reply
    // in the replay, so nothing matches the recording.
    test.set_timeout(SHORTER);
    let judged = test.run(&["judge", "--replays", "1", "shop.unblame"], 3);
    assert!(
        judged.contains("With nothing undone, 1 of 2 requests do not get the recorded status."),
        "{judged}"
    );
    assert!(
        judged.contains(
            "In the replays, some requests got no reply, because a service sent nothing for 1 second. If a service is only slow, raise `timeout` in the config file."
        ),
        "{judged}"
    );
    test.assert_clean();
}

#[test]
fn a_reply_that_takes_longer_than_the_timeout_names_timeout() {
    let test = Test::new("shorter", SHORTER);
    let recorded = test.record("/report,/buy");
    assert!(
        recorded.contains("2 of the 2 requests to shop failed."),
        "{recorded}"
    );
    assert!(
        recorded.contains(
            "1 request got no reply, because a service sent nothing for 1 second. If a service is only slow, raise `timeout` in the config file."
        ),
        "{recorded}"
    );
    assert_eq!(
        test.recorded("/report"),
        Err("timed out: the server sent nothing for 1 second. A slow service needs a higher `timeout`.".to_owned())
    );
    test.assert_clean();
}

#[test]
fn a_stream_of_events_is_refused() {
    let test = Test::new("stream", LONGER);
    let recorded = test.record("/events,/buy");
    assert!(
        recorded.contains("2 of the 2 requests to shop failed."),
        "{recorded}"
    );
    // It fails because it is a stream, not because it takes too long.
    assert!(!recorded.contains("got no reply"), "{recorded}");
    let reason = test.recorded("/events").unwrap_err();
    assert!(reason.contains("streams are not supported"), "{reason}");
    test.assert_clean();
}
