//! Runs the `unblame` program like a user would.
//!
//! The services in these tests are small shell commands. unblame runs them
//! in a network namespace, so a service that must accept connections has to
//! listen in there: `READY` in a config file stands for the stock service of
//! the demo, which listens and prints its address. A service that listens on
//! the port that unblame gives it runs this test program again, as the test
//! [`service`]. Every process that a test starts gets a mark in its
//! environment, so the test can find any that are left.

use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// A service that accepts connections and prints its address.
const READY: &str = "unblame-demo stock v1";

/// A folder of the test's own, with the config file and a temporary folder
/// for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new(name: &str) -> Self {
        let mark = format!("{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        Self { dir, mark }
    }

    /// Writes the config file. `READY` in the text becomes the command of a
    /// service that is ready at once.
    fn config(&self, text: &str) -> PathBuf {
        let path = self.dir.join("unblame.conf");
        fs::write(&path, text.replace("READY", READY)).unwrap();
        path
    }

    /// Runs unblame, with the demo on the `PATH`.
    fn command(&self, args: &[&str]) -> Command {
        // `cargo test` builds the demo too, because the demo has tests.
        let demo = Path::new(UNBLAME).with_file_name("unblame-demo");
        assert!(
            demo.exists(),
            "{} is missing. Build it with `cargo build -p unblame-demo`.",
            demo.display()
        );
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut folders = vec![demo.parent().unwrap().to_owned()];
        folders.extend(std::env::split_paths(&path));
        let mut command = Command::new(UNBLAME);
        command
            .args(args)
            .current_dir(&self.dir)
            .env(MARK, &self.mark)
            .env("TMPDIR", self.dir.join("tmp"))
            .env("PATH", std::env::join_paths(folders).unwrap());
        command
    }

    fn run(&self, args: &[&str]) -> Run {
        Run(self.command(args).output().unwrap())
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

struct Run(Output);

impl Run {
    fn code(&self) -> Option<i32> {
        self.0.status.code()
    }

    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }

    #[track_caller]
    fn assert(&self, code: i32, out: &[&str], err: &[&str]) {
        let (stdout, stderr) = (self.stdout(), self.stderr());
        let shown = format!(
            "exit {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            self.code()
        );
        assert_eq!(self.code(), Some(code), "{shown}");
        for words in out {
            assert!(stdout.contains(words), "no {words:?} in {shown}");
        }
        for words in err {
            assert!(stderr.contains(words), "no {words:?} in {shown}");
        }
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

fn script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The settings of [`service`], from the environment.
const LISTEN: &str = "UNBLAME_TEST_LISTEN";
const PROBE: &str = "UNBLAME_TEST_PROBE";
const REPORT: &str = "UNBLAME_TEST_REPORT";

/// A shell command that runs [`service`]: it sets its settings and runs this
/// test program again with that one test. `settings` are like `A=1 B=2`.
fn service_command(settings: &str) -> String {
    let program = std::env::current_exe().unwrap();
    format!(
        "exec env {settings} '{}' --exact service --quiet",
        program.display()
    )
}

/// Not a test of its own, but a service for the other tests. Without its
/// settings it does nothing. With them, it first tries to connect to each
/// address in `UNBLAME_TEST_PROBE` and writes how that went to the file
/// `UNBLAME_TEST_REPORT`. Then it listens on the port `UNBLAME_TEST_LISTEN`
/// until its input closes.
#[test]
fn service() {
    let Ok(port) = std::env::var(LISTEN) else {
        return;
    };
    if let (Ok(targets), Ok(report)) = (std::env::var(PROBE), std::env::var(REPORT)) {
        let mut text = String::new();
        for target in targets.split_whitespace() {
            let address: SocketAddr = target.parse().unwrap();
            let _ = match TcpStream::connect_timeout(&address, Duration::from_secs(2)) {
                Ok(_) => writeln!(text, "{target} connected"),
                Err(error) => writeln!(text, "{target} failed: {error}"),
            };
        }
        fs::write(report, text).unwrap();
    }
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
    drop(listener);
}

/// The address of this machine on its network, if it has one.
fn machine_address() -> Option<IpAddr> {
    // Connecting a UDP socket sends nothing. It only picks the route.
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// How many connections arrive at the listener within half a second.
fn arrived(listener: &TcpListener) -> usize {
    listener.set_nonblocking(true).unwrap();
    let mut count = 0;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(500) {
        match listener.accept() {
            Ok(_) => count += 1,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("{error}"),
        }
    }
    count
}

#[test]
fn a_service_in_a_copy_reaches_only_the_copy() {
    let test = Test::new("network");
    // Another program on this machine, on every address of it.
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut outside = vec![format!("127.0.0.1:{port}")];
    if let Some(ip) = machine_address() {
        outside.push(SocketAddr::new(ip, port).to_string());
    }
    // An address of another machine, which no real network uses.
    outside.push("192.0.2.1:80".to_owned());
    let report = test.dir.join("report");

    // Outside unblame, the same service reaches the program, so the test can
    // fail.
    let here = outside[..outside.len() - 1].join(" ");
    let status = Command::new("sh")
        .args([
            "-c",
            &service_command(&format!(
                "{LISTEN}=0 {PROBE}='{here}' {REPORT}='{}'",
                report.display()
            )),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let found = fs::read_to_string(&report).unwrap();
    assert_eq!(
        found.matches(" connected\n").count(),
        outside.len() - 1,
        "{found}"
    );
    assert_eq!(arrived(&listener), outside.len() - 1);
    fs::remove_file(&report).unwrap();

    // In a copy, b calls a, the program on this machine, and the other one.
    script(
        &test.dir.join("probe.sh"),
        &format!(
            "#!/bin/sh\n{}\n",
            service_command(&format!(
                "{LISTEN}=\"$1\" {PROBE}=\"$2 {}\" {REPORT}='{}'",
                outside.join(" "),
                report.display()
            ))
        ),
    );
    test.config(
        "entry = b\n\
         [a]\n\
         new = READY\n\
         address = printed\n\
         [b]\n\
         new = ./probe.sh {port} {a}\n",
    );
    test.run(&["check"]).assert(
        0,
        &["  b  ready at 127.0.0.1:", "no change to test yet"],
        &[],
    );
    let found = fs::read_to_string(&report).unwrap();
    let lines: Vec<&str> = found.lines().collect();
    assert_eq!(lines.len(), outside.len() + 1, "{found}");
    assert!(lines[0].ends_with(" connected"), "b reaches a: {found}");
    for (line, target) in lines[1..].iter().zip(&outside) {
        assert!(line.starts_with(&format!("{target} failed: ")), "{found}");
    }
    assert_eq!(arrived(&listener), 0, "nothing arrived from the copy");
    test.assert_clean();
}

#[test]
fn the_printed_address_leads_into_the_copy() {
    use std::io::{BufRead, BufReader, Read, Write};
    let test = Test::new("way-in");
    // b never gets ready, so the copy runs until the test stops it.
    test.config(
        "entry = b\n\
         wait = 60\n\
         [a]\n\
         new = READY\n\
         address = printed\n\
         [b]\n\
         new = sh -c 'touch \"$0/b-started\"; exec sleep 600' {here} {port}\n",
    );
    let mut unblame = test
        .command(&["check"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(unblame.stdout.take().unwrap());
    let address = loop {
        let mut line = String::new();
        assert!(output.read_line(&mut line).unwrap() > 0, "no address");
        if let Some(rest) = line.trim().strip_prefix("a  ready at ") {
            break rest.split(' ').next().unwrap().to_owned();
        }
    };
    // The demo's stock service answers like a web server, and closes when
    // asked to.
    let mut stream = TcpStream::connect(&address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"GET /stock HTTP/1.1\r\nhost: a\r\nconnection: close\r\n\r\n")
        .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 "), "{reply}");
    // Kill only when b runs and the guard knows it. A service that unblame
    // has started but not yet told the guard about stays, a known limit.
    let started = test.dir.join("b-started");
    assert!(wait_until(Duration::from_secs(10), || started.exists()));
    // unblame, the guard, the holder of the network namespace, a and b.
    assert!(
        wait_until(Duration::from_secs(10), || test.left().len() == 5),
        "{:?}",
        test.left()
    );
    unblame.kill().unwrap();
    unblame.wait().unwrap();
    test.assert_clean();
}

/// Whether this system lets a normal user make a network namespace.
fn namespaces_allowed() -> bool {
    Command::new("unshare")
        .args(["--user", "--net", "true"])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn no_service_starts_if_the_system_allows_no_namespace() {
    let test = Test::new("refused");
    test.config(
        "entry = a\n\
         [a]\n\
         new = sh -c 'touch \"$0/started\"; exec sleep 600' {here} {port}\n",
    );
    let mut command = test.command(&["check"]);
    // Inside a user namespace of the test's own, the test may set how many
    // more can be made, and sets it to none. On a system that allows no
    // namespace at all, unblame runs as it is.
    if namespaces_allowed() {
        let unblame = command;
        command = Command::new("unshare");
        command
            .args([
                "--user",
                "--map-root-user",
                "sh",
                "-c",
                "echo 0 > /proc/sys/user/max_user_namespaces && exec \"$0\" check",
                UNBLAME,
            ])
            .current_dir(&test.dir)
            .envs(
                unblame
                    .get_envs()
                    .filter_map(|(key, value)| Some((key, value?))),
            );
    }
    let run = Run(command.output().unwrap());
    run.assert(
        1,
        &[],
        &[
            "error: could not give the copy a network namespace of its own: could not make a user and network namespace: ",
            "To check, run `unshare --user --net true` without sudo",
            "CONFIG.md#no-calls-to-other-machines",
        ],
    );
    assert!(!run.stdout().contains("ready"), "{}", run.stdout());
    assert!(!run.stderr().contains("It printed"), "{}", run.stderr());
    assert!(!test.dir.join("started").exists(), "a service started");
    test.assert_clean();
}

#[test]
fn help_version_and_a_wrong_command_line() {
    let test = Test::new("help");
    let version = format!("unblame {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(test.run(&["--version"]).stdout(), version);
    test.run(&["--help"])
        .assert(0, &["unblame check [--config <file>]", "Exit codes"], &[]);
    test.run(&[])
        .assert(2, &[], &["no command given", "unblame --help"]);
    test.run(&["blame"])
        .assert(2, &[], &["unknown command `blame`"]);
    test.run(&["check", "-c"])
        .assert(2, &[], &["--config needs a file name"]);
    test.run(&["check"]).assert(
        1,
        &[],
        &[
            "cannot read unblame.conf",
            "Name the config file with --config",
        ],
    );
    test.assert_clean();
}

/// A pipe that nobody reads. Its reading end is closed before unblame
/// starts, so every write to it fails with "broken pipe", as after
/// `unblame check | head -1`.
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Stdio::from(writer)
}

#[test]
fn a_closed_output_is_no_crash() {
    let test = Test::new("closed");
    let with_closed_stdout =
        |args: &[&str]| Run(test.command(args).stdout(closed_pipe()).output().unwrap());
    let with_closed_stderr =
        |args: &[&str]| Run(test.command(args).stderr(closed_pipe()).output().unwrap());
    for args in [&["--help"][..], &["--version"]] {
        let run = with_closed_stdout(args);
        assert_eq!(run.code(), Some(0), "{args:?}: {}", run.stderr());
        assert_eq!(run.stderr(), "", "{args:?}");
    }
    test.config("entry = a\n[a]\nnew = READY\nold = READY\naddress = printed\n");
    let run = with_closed_stdout(&["check"]);
    assert_eq!(run.code(), Some(0), "{}", run.stderr());
    assert_eq!(run.stderr(), "");
    test.assert_clean();

    // Without the fix, a panic here would end unblame with 101.
    assert_eq!(with_closed_stderr(&["blame"]).code(), Some(2));
    test.config("entry = a\n[a]\nnew = ./a --port 8080\n");
    let run = with_closed_stderr(&["check"]);
    assert_eq!(run.code(), Some(1));
    assert_eq!(run.stdout(), "");
    test.assert_clean();
}

#[test]
fn a_mistake_in_the_file_names_the_file_and_the_line() {
    let test = Test::new("mistake");
    test.config("entry = a\n\n[a]\nnew = ./a --port 8080\n");
    test.run(&["check"]).assert(
        1,
        &[],
        &["error: unblame.conf, line 4: the command does not use {port}"],
    );
    let path = test.config("# nothing yet\n");
    let path = path.to_str().unwrap();
    test.run(&["check", "--config", path]).assert(
        1,
        &[],
        &[&format!("error: {path}: the file lists no services")],
    );
    test.assert_clean();
}

#[test]
fn the_demo_shop_starts_and_stops() {
    let test = Test::new("demo");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("demo.conf");
    let run = test.run(&["check", "--config", config.to_str().unwrap()]);
    run.assert(
        0,
        &[
            "3 services, customers call shop.",
            "Starting the new version of every service:",
            "  stock    ready at 127.0.0.1:",
            "  payment  ready at 127.0.0.1:",
            "  shop     ready at 127.0.0.1:",
            ", the entry",
            "Starting the old version of every service:",
            "Every service starts and stops. 3 changes can be tested: stock, payment and shop.",
        ],
        &[],
    );
    assert_eq!(run.stdout().matches("Stopped them again.").count(), 2);
    assert!(
        !run.stdout().contains("the rest"),
        "every service has an old version"
    );
    assert_eq!(run.stderr(), "");
    test.assert_clean();
}

#[test]
fn a_service_that_stops_early_is_named_with_its_output() {
    let test = Test::new("early");
    test.config(
        "entry = shop\n\
         [stock]\n\
         new = sh -c 'echo 127.0.0.1:0 is not it; exec sleep 600'\n\
         address = printed\n\
         [shop]\n\
         new = sh -c 'echo starting; echo no database >&2; exit 3' sh {port}\n",
    );
    // stock comes first, and its first line is not an address.
    test.run(&["check"]).assert(
        1,
        &[],
        &[
            "`stock` printed `127.0.0.1:0 is not it` as its first line",
            "| 127.0.0.1:0 is not it",
        ],
    );
    test.assert_clean();

    test.config(
        "entry = shop\n\
         [stock]\n\
         new = READY\n\
         address = printed\n\
         [shop]\n\
         new = sh -c 'echo starting; echo no database >&2; exit 3' sh {port}\n",
    );
    test.run(&["check"]).assert(
        1,
        &["  stock  ready at "],
        &[
            "error: `shop` stopped before it was ready (exit status: 3).",
            "The last lines it printed:",
            "  | starting",
            "  | no database",
        ],
    );
    test.assert_clean();

    // Only the last 20 lines are shown.
    test.config("entry = a\n[a]\nnew = sh -c 'seq 1 30; exit 3' sh {port}\n");
    let run = test.run(&["check"]);
    run.assert(1, &[], &["  | 11\n", "  | 30\n"]);
    assert!(!run.stderr().contains("  | 10\n"), "{}", run.stderr());
    test.assert_clean();
}

#[test]
fn a_service_that_never_gets_ready_is_named_and_stopped() {
    let test = Test::new("never");
    test.config(
        "entry = shop\n\
         wait = 1\n\
         [stock]\n\
         new = READY\n\
         address = printed\n\
         [shop]\n\
         new = sh -c 'echo calls $0; exec sleep 600' {stock} {port}\n",
    );
    let started = Instant::now();
    let run = test.run(&["check"]);
    run.assert(
        1,
        &[],
        &[
            "`shop` did not accept connections on 127.0.0.1:",
            "within 1 second. Check that it listens",
            "  | calls 127.0.0.1:",
        ],
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    test.assert_clean();

    test.config("entry = a\nwait = 1\n[a]\nnew = sleep 600\naddress = printed\n");
    test.run(&["check"]).assert(
        1,
        &[],
        &[
            "`a` did not print its address within 1 second",
            "It printed nothing.",
        ],
    );
    test.assert_clean();
}

#[test]
fn a_program_that_cannot_run_is_an_error() {
    let test = Test::new("missing");
    test.config("entry = a\n[a]\nnew = ./no-such-program {port}\n");
    test.run(&["check"]).assert(
        1,
        &[],
        &[
            "could not run",
            "no-such-program` for `a`, from line 3 of the config file",
        ],
    );
    test.assert_clean();
}

#[test]
fn the_old_versions_are_checked_too() {
    let test = Test::new("old");
    test.config(
        "entry = a\n\
         [a]\n\
         new = READY\n\
         old = sh -c 'echo old is broken >&2; exit 4'\n\
         address = printed\n\
         [b]\n\
         new = READY\n\
         address = printed\n",
    );
    test.run(&["check"]).assert(
        1,
        &["Starting the old version of a, and the new version of the rest:"],
        &[
            "error: with the old versions, `a` stopped before it was ready (exit status: 4).",
            "| old is broken",
        ],
    );
    test.assert_clean();

    test.config("entry = a\n[a]\nnew = READY\naddress = printed\n");
    test.run(&["check"])
        .assert(0, &["no change to test yet"], &[]);
    test.assert_clean();
}

#[test]
fn a_service_that_stops_after_it_was_ready_is_an_error() {
    let test = Test::new("after");
    // a is ready at once and ends after 1 second. b is ready after 2.
    test.config(
        "entry = b\n\
         [a]\n\
         new = sh -c 'exec 3<&0; READY <&3 & sleep 1; echo bye'\n\
         address = printed\n\
         [b]\n\
         new = sh -c 'sleep 2; exec READY'\n\
         address = printed\n",
    );
    test.run(&["check"]).assert(
        1,
        &[],
        &[
            "`a` was ready, but stopped by itself before unblame stopped it (exit status: 0).",
            "| bye",
        ],
    );
    test.assert_clean();
}

#[test]
fn placeholders_folders_and_saved_files() {
    let test = Test::new("places");
    let here = &test.dir;
    fs::create_dir_all(here.join("saved/inner")).unwrap();
    fs::write(here.join("saved/inner/stock.txt"), "20 laptops").unwrap();
    // a takes its port from unblame, tells the test, and listens on it.
    script(
        &here.join("bin/a.sh"),
        &format!(
            "#!/bin/sh\necho \"$2\" > \"$1/a-port\"\n{}\n",
            service_command(&format!("{LISTEN}=\"$2\""))
        ),
    );
    // b shows what it got, then runs the ready service it was given.
    script(
        &here.join("bin/b.sh"),
        "#!/bin/sh\n{ pwd; echo \"$2\"; echo \"$3\"; cat inner/stock.txt; echo; } > \"$1/b-saw\"\nshift 3\nexec \"$@\"\n",
    );
    let config = test.config(
        "entry = b\n\
         [b]\n\
         new = ./bin/b.sh {here} {dir} {a} READY\n\
         address = printed\n\
         files = saved\n\
         [a]\n\
         new = ./bin/a.sh {here} {port}\n",
    );
    // From another folder, so that ./bin is found next to the config file.
    let mut command = test.command(&["check", "-c", config.to_str().unwrap()]);
    let run = Run(command.current_dir("/").output().unwrap());
    let port = fs::read_to_string(here.join("a-port")).unwrap();
    let port = port.trim();
    run.assert(
        0,
        &[
            "  a  ready at 127.0.0.1:",
            ", the entry",
            "no change to test yet",
        ],
        &[],
    );

    let saw = fs::read_to_string(here.join("b-saw")).unwrap();
    let saw: Vec<&str> = saw.lines().collect();
    let dir = Path::new(saw[1]);
    assert_eq!(saw[0], saw[1], "b runs in its own folder");
    assert_eq!(dir.file_name().unwrap(), "b");
    let copy = dir.parent().unwrap();
    assert_eq!(
        copy.parent().unwrap(),
        fs::canonicalize(here.join("tmp")).unwrap()
    );
    assert!(
        copy.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("unblame-")
    );
    assert_eq!(saw[2], format!("127.0.0.1:{port}"));
    assert_eq!(saw[3], "20 laptops");
    assert_eq!(
        fs::read_to_string(here.join("saved/inner/stock.txt")).unwrap(),
        "20 laptops",
        "the saved files are copied, not moved"
    );
    test.assert_clean();
}

/// Starts a check that waits for a service that never gets ready, and
/// returns once both services are running.
fn start_waiting(test: &Test, own_group: bool) -> std::process::Child {
    test.config(
        "entry = b\n\
         wait = 60\n\
         [a]\n\
         new = READY\n\
         address = printed\n\
         [b]\n\
         new = sh -c 'echo started > \"$0/b-started\"; exec sleep 600' {here} {port}\n",
    );
    let mut command = test.command(&["check"]);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    if own_group {
        command.process_group(0);
    }
    let child = command.spawn().unwrap();
    let started = test.dir.join("b-started");
    assert!(wait_until(Duration::from_secs(10), || started.exists()));
    // unblame, the guard, the holder of the network namespace, a and b.
    assert!(
        wait_until(Duration::from_secs(10), || test.left().len() == 5),
        "{:?}",
        test.left()
    );
    child
}

#[test]
fn nothing_is_left_when_unblame_is_killed() {
    let test = Test::new("kill");
    let mut unblame = start_waiting(&test, false);
    unblame.kill().unwrap();
    unblame.wait().unwrap();
    test.assert_clean();
}

#[test]
fn nothing_is_left_after_ctrl_c() {
    let test = Test::new("ctrl-c");
    let mut unblame = start_waiting(&test, true);
    // A terminal sends Ctrl-C to the whole process group in front.
    let group = format!("-{}", unblame.id());
    let status = Command::new("kill")
        .args(["-s", "INT", "--", &group])
        .status()
        .unwrap();
    assert!(status.success());
    unblame.wait().unwrap();
    test.assert_clean();
}

#[test]
fn the_guard_only_removes_folders_that_unblame_made() {
    use std::io::Write;
    let test = Test::new("guard");
    let theirs = test.dir.join("theirs");
    let ours = test.dir.join("tmp").join("unblame-1-2");
    fs::create_dir_all(theirs.join("inner")).unwrap();
    fs::create_dir_all(ours.join("inner")).unwrap();
    let mut guard = test
        .command(&["internal-guard"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = guard.stdin.take().unwrap();
    writeln!(input, "+folder {}", theirs.display()).unwrap();
    writeln!(input, "+folder {}", ours.display()).unwrap();
    // The end of the input means that unblame has ended.
    drop(input);
    assert!(guard.wait().unwrap().success());
    assert!(theirs.join("inner").exists(), "not made by unblame");
    assert!(!ours.exists());
}
