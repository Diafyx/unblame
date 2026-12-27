//! Runs the `unblame` program like a user would.
//!
//! The services in these tests are small shell commands. A service that must
//! accept connections prints the address of a listener that the test holds
//! open, with `address = printed`. Every process that a test starts gets a
//! mark in its environment, so the test can find any that are left.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// A folder of the test's own, with the config file and a temporary folder
/// for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
    /// Holds a port open, so a service can print its address and be ready.
    listener: TcpListener,
}

impl Test {
    fn new(name: &str) -> Self {
        let mark = format!("{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        Self {
            dir,
            mark,
            listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        }
    }

    /// The address of the listener, which counts as a ready service.
    fn ready(&self) -> String {
        self.listener.local_addr().unwrap().to_string()
    }

    /// Writes the config file. `READY` in the text becomes the address of the
    /// listener.
    fn config(&self, text: &str) -> PathBuf {
        let path = self.dir.join("unblame.conf");
        fs::write(&path, text.replace("READY", &self.ready())).unwrap();
        path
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

#[test]
fn help_version_and_a_wrong_command_line() {
    let test = Test::new("help");
    let version = format!("unblame {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(test.run(&["--version"]).stdout(), version);
    test.run(&["--help"])
        .assert(0, &["unblame check [--config <file>]", "Exit codes"], &[]);
    test.run(&[])
        .assert(2, &[], &["no command given", "unblame --help"]);
    test.run(&["judge"])
        .assert(2, &[], &["unknown command `judge`"]);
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
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("demo.conf");
    let run = Run(test
        .command(&["check", "--config", config.to_str().unwrap()])
        .env("PATH", std::env::join_paths(folders).unwrap())
        .output()
        .unwrap());
    run.assert(
        0,
        &[
            "3 services, customers call shop.",
            "Starting the new version of every service:",
            "  stock    ready at 127.0.0.1:",
            "  payment  ready at 127.0.0.1:",
            "  shop     ready at 127.0.0.1:",
            ", the entry",
            "Starting the old version of stock, payment and shop, and the new version of the rest:",
            "Every service starts and stops. 3 changes can be tested: stock, payment and shop.",
        ],
        &[],
    );
    assert_eq!(run.stdout().matches("Stopped them again.").count(), 2);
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
         new = sh -c 'echo READY; exec sleep 600'\n\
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
         new = sh -c 'echo READY; exec sleep 600'\n\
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
            &format!("  | calls {}", test.ready()),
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
         new = sh -c 'echo READY; exec sleep 600'\n\
         old = sh -c 'echo old is broken; exit 4'\n\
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

    test.config("entry = a\n[a]\nnew = sh -c 'echo READY; exec sleep 600'\naddress = printed\n");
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
         new = sh -c 'echo READY; sleep 1; echo bye'\n\
         address = printed\n\
         [b]\n\
         new = sh -c 'sleep 2; echo READY; exec sleep 600'\n\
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
    // a takes its port from unblame. It tells the test, which then listens
    // on that port for it.
    script(
        &here.join("bin/a.sh"),
        "#!/bin/sh\necho \"$2\" > \"$1/a-port\"\nexec sleep 600\n",
    );
    // b shows what it got, then prints a ready address.
    script(
        &here.join("bin/b.sh"),
        "#!/bin/sh\n{ pwd; echo \"$2\"; echo \"$3\"; cat inner/stock.txt; echo; } > \"$1/b-saw\"\necho \"$4\"\nexec sleep 600\n",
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
    let child = command
        .current_dir("/")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let port_file = here.join("a-port");
    assert!(wait_until(Duration::from_secs(10), || {
        fs::read_to_string(&port_file).is_ok_and(|text| text.ends_with('\n'))
    }));
    let port = fs::read_to_string(&port_file).unwrap().trim().to_owned();
    let _a = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    let run = Run(child.wait_with_output().unwrap());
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
         new = sh -c 'echo READY; exec sleep 600'\n\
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
    // unblame, the guard, a and b.
    assert!(
        wait_until(Duration::from_secs(10), || test.left().len() == 4),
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
