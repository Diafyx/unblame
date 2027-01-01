//! Runs `unblame judge` on a failure that needs two changes undone together.
//!
//! The services are this test program, run again with a setting that makes
//! it a service:
//!
//! - [`part`] answers `200 ok` in its old version and `500 broken` in its
//!   new one. Two of them run, `a` and `b`.
//! - [`shop`] is the entry. It asks `a` and `b`, and answers `200` only if
//!   both work. Its old and new version are the same.
//! - [`customer`] is the command that `unblame record` runs. It sends two
//!   orders to the shop.
//!
//! With the new versions, `a` and `b` each break every order on their own, so
//! undoing one of them fixes nothing. Only undoing both does.
//!
//! Every process that a test starts gets a mark in its environment, so the
//! test can find any that are left.

use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};
use unblame_http::{Request, Response};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// The port a service listens on.
const PORT: &str = "UNBLAME_TEST_PORT";
/// `old` or `new`: the version of a part.
const VERSION: &str = "UNBLAME_TEST_VERSION";
/// The addresses of the parts, for the shop.
const PART_A: &str = "UNBLAME_TEST_PART_A";
const PART_B: &str = "UNBLAME_TEST_PART_B";
/// Set for the customer.
const CUSTOMER: &str = "UNBLAME_TEST_CUSTOMER";

/// A folder of the test's own, with the config file and a temporary folder
/// for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new(name: &str) -> Self {
        let mark = format!("together-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        fs::write(dir.join("unblame.conf"), config()).unwrap();
        Self { dir, mark }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(UNBLAME)
            .args(args)
            .current_dir(&self.dir)
            .env(MARK, &self.mark)
            .env("TMPDIR", self.dir.join("tmp"))
            .output()
            .unwrap()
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
    /// take a moment, so this waits up to 15 seconds.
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

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The command that runs this test program as one of the services.
fn helper(settings: &str, name: &str) -> String {
    let program = std::env::current_exe().unwrap();
    format!(
        "env {settings} '{}' --exact {name} --quiet",
        program.display()
    )
}

/// Two parts and a shop, each with an old and a new version.
fn config() -> String {
    let part = format!("{PORT}={{port}}");
    let shop = helper(
        &format!("{PORT}={{port}} {PART_A}={{a}} {PART_B}={{b}}"),
        "shop",
    );
    format!(
        "entry = shop\n\
         \n\
         [a]\n\
         old = {}\n\
         new = {}\n\
         \n\
         [b]\n\
         old = {}\n\
         new = {}\n\
         \n\
         [shop]\n\
         old = {shop}\n\
         new = {shop}\n",
        helper(&format!("{part} {VERSION}=old"), "part"),
        helper(&format!("{part} {VERSION}=new"), "part"),
        helper(&format!("{part} {VERSION}=old"), "part"),
        helper(&format!("{part} {VERSION}=new"), "part"),
    )
}

/// Not a test of its own, but a part for the other tests. Without its
/// settings it does nothing. It answers until its input closes.
#[test]
fn part() {
    let (Ok(port), Ok(version)) = (std::env::var(PORT), std::env::var(VERSION)) else {
        return;
    };
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    thread::spawn(move || {
        unblame_http::serve(&listener, move |_| {
            if version == "old" {
                Response::new(200, "ok")
            } else {
                Response::new(500, "broken")
            }
        })
    });
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
}

/// Not a test of its own, but the shop for the other tests. Without its
/// settings it does nothing. It answers until its input closes.
#[test]
fn shop() {
    let (Ok(port), Ok(a), Ok(b)) = (
        std::env::var(PORT),
        std::env::var(PART_A),
        std::env::var(PART_B),
    ) else {
        return;
    };
    let parts: [SocketAddr; 2] = [a.parse().unwrap(), b.parse().unwrap()];
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    thread::spawn(move || {
        unblame_http::serve(&listener, move |_| {
            let works = parts.iter().all(|&part| {
                unblame_http::send(part, &Request::new("GET", "/"))
                    .is_ok_and(|reply| reply.status == 200)
            });
            if works {
                Response::new(200, "ordered")
            } else {
                Response::new(502, "a part is broken")
            }
        })
    });
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
}

/// Not a test of its own, but the customer that `unblame record` runs.
#[test]
fn customer() {
    if std::env::var(CUSTOMER).is_err() {
        return;
    }
    let entry: SocketAddr = std::env::var("UNBLAME_ENTRY").unwrap().parse().unwrap();
    for order in ["/order/1", "/order/2"] {
        unblame_http::send(entry, &Request::new("POST", order)).unwrap();
    }
}

#[test]
fn two_changes_that_each_break_the_orders_are_named_together() {
    let test = Test::new("both");
    let program = std::env::current_exe().unwrap();
    let setting = format!("{CUSTOMER}=1");
    let recorded = test.run(&[
        "record",
        "orders.unblame",
        "--",
        "env",
        &setting,
        program.to_str().unwrap(),
        "--exact",
        "customer",
        "--quiet",
    ]);
    assert!(recorded.status.success(), "{}", text(&recorded.stderr));
    assert!(
        text(&recorded.stdout).contains("2 of the 2 requests to shop failed."),
        "{}",
        text(&recorded.stdout)
    );
    test.assert_clean();

    let judged = test.run(&["judge", "orders.unblame"]);
    let stdout = text(&judged.stdout);
    let stderr = text(&judged.stderr);
    assert_eq!(judged.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(
        stdout.ends_with(
            "\
  a: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  b: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  all changes together: confirmed by replay, undoing them fixes 2 of 2 failed requests (3 replays)
  b and shop together: ruled out, undoing them fixes 0 of 2 failed requests (3 replays)
  a and shop together: ruled out, undoing them fixes 0 of 2 failed requests (3 replays)
  a and b together: confirmed by replay, undoing them fixes 2 of 2 failed requests (3 replays)
The cause is a and b together: undoing both fixes every failed request.
"
        ),
        "{stdout}"
    );
    // 3 copies with nothing undone, 3 for each change, 3 with all of them,
    // and 3 for each of the three smaller sets.
    assert_eq!(stderr.lines().count(), 24, "{stderr}");
    assert!(
        stderr.contains("Copy 22: the old versions of a and b\n"),
        "{stderr}"
    );
    test.assert_clean();

    // The same as JSON, with the replays once each.
    let judged = test.run(&["judge", "--json", "--replays", "1", "orders.unblame"]);
    let stdout = text(&judged.stdout);
    assert_eq!(judged.status.code(), Some(0), "{stdout}");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(
        stdout.starts_with(
            "{\"version\":1,\"conclusion\":\"together\",\"found\":true,\
             \"causes\":[],\"needed\":[\"a\",\"b\"],"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "\"together\":{\"changes\":[\"a\",\"b\",\"shop\"],\"verdict\":\"confirmed\",\"fixed\":2,"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            ",{\"changes\":[\"a\",\"b\"],\"verdict\":\"confirmed\",\"fixed\":2,\
             \"new_problems\":0,\"replays\":1,\"unstable\":false,\"not_started\":null}]"
        ),
        "{stdout}"
    );
    test.assert_clean();
}
