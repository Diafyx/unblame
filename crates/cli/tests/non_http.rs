//! Runs unblame on a system with a service that does not speak HTTP, like a
//! database: `http = no` in the config file.
//!
//! The services are this test program, run again with a setting that makes
//! it a service:
//!
//! - [`store`] keeps prices. It speaks a protocol of its own: a line like
//!   `price pen` in, a line like `120` or `none` out. It reads its prices
//!   from `prices.txt` in its folder, which `files` fills. Its new version
//!   has a bug: it loses the first price.
//! - [`shop`] is the entry. It speaks HTTP and asks the store for prices.
//! - [`customer`] is the command that `unblame record` runs. It asks the shop
//!   for the price of a pen and of a book.
//!
//! Every process that a test starts gets a mark in its environment, so the
//! test can find any that are left.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use unblame_http::{Request, Response};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// The port a service listens on.
const PORT: &str = "UNBLAME_TEST_PORT";
/// `old` or `new`: the version of the store.
const VERSION: &str = "UNBLAME_TEST_VERSION";
/// The address of the store, for the shop.
const STORE: &str = "UNBLAME_TEST_STORE";
/// Set for the customer.
const CUSTOMER: &str = "UNBLAME_TEST_CUSTOMER";

/// A folder of the test's own, with the config file, the store's saved
/// prices and a temporary folder for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new(name: &str) -> Self {
        let mark = format!("non-http-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        fs::create_dir_all(dir.join("store-data")).unwrap();
        fs::write(dir.join("store-data/prices.txt"), "pen 120\nbook 1200\n").unwrap();
        fs::write(dir.join("unblame.conf"), config()).unwrap();
        Self { dir, mark }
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

    fn run(&self, args: &[&str]) -> Output {
        let output = self.command(args).output().unwrap();
        assert!(
            output.status.success(),
            "unblame {args:?} failed:\n{}\n{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        output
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

/// The store does not speak HTTP. Both the store and the shop have a change,
/// and only the change to the store breaks things.
fn config() -> String {
    let store = format!("{PORT}={{port}}");
    let shop = format!("{PORT}={{port}} {STORE}={{store}}");
    format!(
        "entry = shop\n\
         \n\
         [store]\n\
         old = {}\n\
         new = {}\n\
         http = no\n\
         files = store-data\n\
         \n\
         [shop]\n\
         old = {}\n\
         new = {}\n",
        helper(&format!("{store} {VERSION}=old"), "store"),
        helper(&format!("{store} {VERSION}=new"), "store"),
        helper(&format!("{shop} {VERSION}=old"), "shop"),
        helper(&format!("{shop} {VERSION}=new"), "shop"),
    )
}

/// Not a test of its own, but the store for the other tests. Without its
/// settings it does nothing. It answers until its input closes.
#[test]
fn store() {
    let (Ok(port), Ok(version)) = (std::env::var(PORT), std::env::var(VERSION)) else {
        return;
    };
    // The service starts in its own folder, which holds a copy of `files`.
    let saved = fs::read_to_string("prices.txt").unwrap();
    let mut prices: Vec<(String, String)> = saved
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(item, price)| (item.to_owned(), price.to_owned()))
        .collect();
    if version == "new" {
        // The bug of the new version.
        prices.remove(0);
    }
    let prices = Arc::new(prices);
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let prices = Arc::clone(&prices);
            thread::spawn(move || answer(&stream, &prices));
        }
    });
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
}

/// Answers one `price <item>` line. unblame's check that the store is ready
/// connects and sends nothing, which ends here too.
fn answer(stream: &TcpStream, prices: &[(String, String)]) {
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let item = line.trim().strip_prefix("price ").unwrap_or_default();
    let price = prices
        .iter()
        .find(|(name, _)| name == item)
        .map_or("none", |(_, price)| price.as_str());
    let _ = writeln!(&*stream, "{price}");
}

/// Not a test of its own, but the shop for the other tests. Without its
/// settings it does nothing. It answers until its input closes.
#[test]
fn shop() {
    let (Ok(port), Ok(store)) = (std::env::var(PORT), std::env::var(STORE)) else {
        return;
    };
    let store: SocketAddr = store.parse().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    thread::spawn(move || {
        unblame_http::serve(&listener, move |request| {
            let item = request.path.strip_prefix("/price/").unwrap_or_default();
            match ask(store, item) {
                Ok(price) if price != "none" => Response::new(200, format!("{item}: {price}")),
                Ok(_) => Response::new(500, format!("no price for {item}")),
                Err(error) => Response::new(502, format!("the store did not answer: {error}")),
            }
        })
    });
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
}

fn ask(store: SocketAddr, item: &str) -> io::Result<String> {
    let stream = TcpStream::connect_timeout(&store, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    writeln!(&stream, "price {item}")?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Not a test of its own, but the customer that `unblame record` runs.
#[test]
fn customer() {
    if std::env::var(CUSTOMER).is_err() {
        return;
    }
    let entry: SocketAddr = std::env::var("UNBLAME_ENTRY").unwrap().parse().unwrap();
    for item in ["pen", "book"] {
        unblame_http::send(entry, &Request::new("GET", &format!("/price/{item}"))).unwrap();
    }
}

#[test]
fn a_service_that_does_not_speak_http_is_started_but_not_recorded() {
    let test = Test::new("all");

    let checked = text(&test.run(&["check"]).stdout);
    assert!(
        checked
            .contains("Every service starts and stops. 2 changes can be tested: store and shop."),
        "{checked}"
    );

    let program = std::env::current_exe().unwrap();
    let setting = format!("{CUSTOMER}=1");
    let recorded = test.run(&[
        "record",
        "prices.unblame",
        "--",
        "env",
        &setting,
        program.to_str().unwrap(),
        "--exact",
        "customer",
        "--quiet",
    ]);
    let recorded = text(&recorded.stdout);
    assert!(
        recorded.contains("with a recorder in front of each one that speaks HTTP:"),
        "{recorded}"
    );
    assert!(
        recorded.contains(", not recorded (http = no)"),
        "{recorded}"
    );
    assert!(
        recorded.contains("1 of the 2 requests to shop failed."),
        "{recorded}"
    );
    // Only the requests to the shop: the calls to the store went straight
    // to it, not through a recorder.
    let exchanges = unblame_record::load(&test.dir.join("prices.unblame")).unwrap();
    let services: Vec<&str> = exchanges.iter().map(|e| e.service.as_str()).collect();
    assert_eq!(services, ["shop", "shop"]);
    test.assert_clean();

    let judged = text(&test.run(&["judge", "prices.unblame"]).stdout);
    assert!(
        judged.contains("  store: confirmed by replay, undoing it fixes 1 of 1 failed request"),
        "{judged}"
    );
    assert!(judged.contains("  shop: ruled out"), "{judged}");
    assert!(judged.contains("The cause is store."), "{judged}");
    test.assert_clean();
}

#[test]
fn the_entry_must_speak_http() {
    let test = Test::new("entry");
    let config = fs::read_to_string(test.dir.join("unblame.conf")).unwrap();
    let config = config.replace("entry = shop", "entry = store");
    fs::write(test.dir.join("unblame.conf"), config).unwrap();
    let output = test.command(&["check"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let errors = text(&output.stderr);
    assert!(
        errors.contains("line 6: the entry `store` has `http = no`, but the entry must speak HTTP"),
        "{errors}"
    );
    test.assert_clean();
}

#[test]
fn nothing_is_left_when_unblame_is_killed_while_recording() {
    let test = Test::new("kill");
    let mut unblame = test
        .command(&["record", "prices.unblame"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(unblame.stdout.take().unwrap());
    let mut shown = String::new();
    while !shown.contains("Send your requests to") {
        let read = output.read_line(&mut shown).unwrap();
        assert!(read > 0, "unblame ended early:\n{shown}");
    }
    assert!(shown.contains(", not recorded (http = no)"), "{shown}");
    // Both unblame processes, as with `kill -9`. Only the guard is left to
    // stop the store and the shop.
    for pid in test.left() {
        let arguments = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let second = arguments
            .split(|&byte| byte == 0)
            .nth(1)
            .unwrap_or_default();
        if second == b"record" || second == b"internal-record" {
            let status = Command::new("kill")
                .args(["-s", "KILL", &pid.to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
    unblame.wait().unwrap();
    test.assert_clean();
}
