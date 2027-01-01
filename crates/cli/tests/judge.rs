//! Runs `unblame judge` like a user would, on the demo shop.
//!
//! Each test records the demo's orders with the demo's own `record` command,
//! then judges the recording with a config file. Every process that a test
//! starts gets a mark in its environment, so the test can find any that are
//! left.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// The demo shop's config file, as `crates/cli/demo.conf` has it.
fn demo_conf() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("demo.conf")).unwrap()
}

/// A folder of the test's own, with a temporary folder for unblame. It is
/// removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new(name: &str) -> Self {
        let mark = format!("judge-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        Self { dir, mark }
    }

    /// A command with the demo on the `PATH`, this test's mark, and its own
    /// temporary folder.
    fn command(&self, program: &Path, args: &[&str]) -> Command {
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
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.dir)
            .env("PATH", std::env::join_paths(folders).unwrap())
            .env(MARK, &self.mark)
            .env("TMPDIR", self.dir.join("tmp"));
        command
    }

    fn unblame(&self, args: &[&str]) -> Run {
        Run(self.command(Path::new(UNBLAME), args).output().unwrap())
    }

    /// Records the demo's orders after the updates, with the demo's own
    /// `record` command. Returns the file name.
    fn record(&self) -> &'static str {
        let demo = Path::new(UNBLAME).with_file_name("unblame-demo");
        let output = self
            .command(&demo, &["record", "shop.unblame"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        "shop.unblame"
    }

    /// Writes a config file and returns its name.
    fn config(&self, name: &str, text: &str) -> String {
        fs::write(self.dir.join(name), text).unwrap();
        name.to_owned()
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

struct Run(Output);

impl Run {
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
            self.0.status.code()
        );
        assert_eq!(self.0.status.code(), Some(code), "{shown}");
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

#[test]
fn the_payment_update_is_the_cause_in_the_demo_shop() {
    let test = Test::new("demo");
    let recording = test.record();
    let before = fs::read(test.dir.join(recording)).unwrap();
    let config = test.config("demo.conf", &demo_conf());
    let run = test.unblame(&["judge", "--config", &config, recording]);
    run.assert(0, &[], &[]);
    assert_eq!(
        run.stdout(),
        "\
Undoing the change to one service at a time
2 of 6 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  stock: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  payment: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)
  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
The cause is payment.
"
    );
    // 3 copies with nothing undone, then 3 for each change.
    let stderr = run.stderr();
    assert_eq!(stderr.lines().count(), 12, "{stderr}");
    assert!(stderr.starts_with("Copy 1: the new version of every service\n"));
    assert!(stderr.contains("Copy 7: the old version of payment\n"));
    assert_eq!(
        fs::read(test.dir.join(recording)).unwrap(),
        before,
        "unchanged"
    );
    test.assert_clean();
}

#[test]
fn the_report_can_be_json() {
    let test = Test::new("json");
    let recording = test.record();
    let config = test.config("demo.conf", &demo_conf());
    let run = test.unblame(&["judge", "--json", "--config", &config, recording]);
    run.assert(0, &[], &["Copy 12: the old version of shop"]);
    // One line with the JSON, and nothing else.
    let result = |change: &str, verdict: &str, fixed: u8| {
        format!(
            "{{\"change\":\"{change}\",\"verdict\":\"{verdict}\",\"fixed\":{fixed},\
             \"new_problems\":0,\"replays\":3,\"unstable\":false,\"not_started\":null}}"
        )
    };
    assert_eq!(
        run.stdout(),
        format!(
            "{{\"version\":1,\"conclusion\":\"cause\",\"found\":true,\"causes\":[\"payment\"],\
             \"needed\":[],\"requests\":6,\"failures\":2,\
             \"baseline\":{{\"replays\":3,\"mismatches\":0}},\
             \"changes\":[{},{},{}],\"together\":null,\"sets\":[],\
             \"unstable\":false,\"timed_out\":false}}\n",
            result("stock", "ruled_out", 0),
            result("payment", "confirmed", 2),
            result("shop", "ruled_out", 0),
        )
    );
    // Without a cause, the exit code is the same as without --json.
    let config = test.config(
        "no-cause.conf",
        &demo_conf().replace(
            "old = unblame-demo payment v1",
            "old = unblame-demo payment v2",
        ),
    );
    let run = test.unblame(&["judge", "--json", "-c", &config, recording]);
    run.assert(
        3,
        &["{\"version\":1,\"conclusion\":\"not_listed\",\"found\":false,\"causes\":[],"],
        &[],
    );
    assert_eq!(run.stdout().lines().count(), 1, "{}", run.stdout());
    test.assert_clean();
}

#[test]
fn the_number_of_replays_can_be_set() {
    let test = Test::new("replays");
    let recording = test.record();
    let config = test.config("demo.conf", &demo_conf());
    let run = test.unblame(&["judge", "-c", &config, "--replays", "1", recording]);
    run.assert(
        0,
        &[
            "the same requests fail again (1 replay).",
            "  payment: confirmed by replay, undoing it fixes 2 of 2 failed requests (1 replay)",
            "The cause is payment.",
        ],
        &["Copy 4: the old version of shop"],
    );
    assert!(!run.stderr().contains("Copy 5"), "{}", run.stderr());
    test.assert_clean();
}

/// A pipe that nobody reads. Its reading end is closed before unblame
/// starts, so every write to it fails with "broken pipe", as after
/// `unblame judge shop.unblame | head -1`.
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Stdio::from(writer)
}

#[test]
fn judge_goes_on_when_nobody_reads_its_output() {
    let test = Test::new("closed");
    let recording = test.record();
    let config = test.config("demo.conf", &demo_conf());
    let args = ["judge", "-c", &config, "--replays", "1", recording];

    let mut command = test.command(Path::new(UNBLAME), &args);
    let run = Run(command.stdout(closed_pipe()).output().unwrap());
    assert_eq!(run.0.status.code(), Some(0), "{}", run.stderr());
    let stderr = run.stderr();
    assert!(
        stderr.ends_with("Copy 4: the old version of shop\n"),
        "{stderr}"
    );
    test.assert_clean();

    let mut command = test.command(Path::new(UNBLAME), &args);
    let run = Run(command.stderr(closed_pipe()).output().unwrap());
    assert_eq!(run.0.status.code(), Some(0));
    assert!(
        run.stdout().ends_with("The cause is payment.\n"),
        "{}",
        run.stdout()
    );
    test.assert_clean();
}

/// unblame 0.1 wrote version 1 of the format. Its records are laid out the
/// same as in version 2, so a version 2 file with `1` in its version field is
/// what unblame 0.1 would have written.
#[test]
fn a_version_1_recording_can_still_be_judged() {
    let test = Test::new("version1");
    let recording = test.record();
    let path = test.dir.join(recording);
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(
        &bytes[8..12],
        2u32.to_le_bytes(),
        "new recordings are version 2"
    );
    bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
    fs::write(&path, bytes).unwrap();

    let config = test.config("demo.conf", &demo_conf());
    let run = test.unblame(&["judge", "-c", &config, "--replays", "1", recording]);
    run.assert(0, &["The cause is payment."], &[]);
    test.assert_clean();
}

#[test]
fn nothing_is_tested_if_the_first_replay_does_not_match_the_recording() {
    let test = Test::new("mismatch");
    let recording = test.record();
    // Payment's versions are swapped, so with nothing undone the copy runs
    // payment v1, and no order fails as it did in the recording.
    let config = test.config(
        "swapped.conf",
        &demo_conf().replace(
            "old = unblame-demo payment v1\nnew = unblame-demo payment v2",
            "old = unblame-demo payment v2\nnew = unblame-demo payment v1",
        ),
    );
    assert!(
        fs::read_to_string(test.dir.join(&config))
            .unwrap()
            .contains("new = unblame-demo payment v1")
    );
    let run = test.unblame(&["judge", "--config", &config, recording]);
    run.assert(
        3,
        &[
            "With nothing undone, 2 of 6 requests do not get the recorded status.",
            "  stock: cannot tell\n  payment: cannot tell\n  shop: cannot tell\n",
            "A change can be tested only if every replay with nothing undone matches the recording.",
        ],
        &[],
    );
    assert_eq!(run.stderr(), "Copy 1: the new version of every service\n");
    test.assert_clean();
}

#[test]
fn judge_says_when_none_of_the_changes_is_the_cause() {
    let test = Test::new("not-listed");
    let recording = test.record();
    // Payment's old version is its new one too, so the update that broke the
    // orders is not a change that unblame can undo.
    let config = test.config(
        "no-cause.conf",
        &demo_conf().replace(
            "old = unblame-demo payment v1",
            "old = unblame-demo payment v2",
        ),
    );
    let run = test.unblame(&["judge", "--config", &config, recording]);
    run.assert(
        3,
        &[
            "  stock: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)\n\
             \x20 payment: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)\n\
             \x20 shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)\n\
             \x20 all changes together: ruled out, undoing them fixes 0 of 2 failed requests (3 replays)\n\
             Undoing all the changes together fixes none of the failed requests either, \
             so none of the listed changes caused them.",
        ],
        &["Copy 13: the old versions of stock, payment and shop\n"],
    );
    // 3 copies with nothing undone, 3 for each change, and 3 with all of them.
    let stderr = run.stderr();
    assert_eq!(stderr.lines().count(), 15, "{stderr}");
    test.assert_clean();
}

#[test]
fn a_change_whose_old_version_does_not_start_cannot_be_told() {
    let test = Test::new("old-fails");
    let recording = test.record();
    let config = test.config(
        "broken.conf",
        &demo_conf().replace(
            "old = unblame-demo stock v1",
            "old = sh -c 'echo stock v1 is broken >&2; exit 3'",
        ),
    );
    let run = test.unblame(&["judge", "--config", &config, recording]);
    run.assert(
        0,
        &[
            "  stock: cannot tell, because a copy with it undone did not start: \
             could not start the old version of stock: `stock` stopped before it was ready (exit status: 3).\n",
            "  payment: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)",
            "  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)",
            "The cause is payment.",
        ],
        &[
            "Copy 4: the old version of stock\n  It did not start, so that change cannot be tested: \
             `stock` stopped before it was ready (exit status: 3).\n  The last lines it printed:\n    | stock v1 is broken\n",
            "Copy 5: the old version of payment",
        ],
    );
    test.assert_clean();
}

#[test]
fn a_recording_that_does_not_fit_the_config_is_an_error() {
    let test = Test::new("unfit");
    let recording = test.record();
    let config = test.config("renamed.conf", &demo_conf().replace("stock", "goods"));
    test.unblame(&["judge", "--config", &config, recording]).assert(
        1,
        &[],
        &["error: shop.unblame does not fit renamed.conf: the recording has traffic of `stock`, which the config file does not list. Use the config file that the recording was made with."],
    );
    // Stock never fails in the demo.
    let config = test.config(
        "entry.conf",
        &demo_conf().replace("entry = shop", "entry = stock"),
    );
    test.unblame(&["judge", "--config", &config, recording]).assert(
        1,
        &[],
        &["error: shop.unblame does not fit entry.conf: no request to `stock` failed in the recording"],
    );
    fs::write(test.dir.join("other.txt"), "not a recording").unwrap();
    test.unblame(&["judge", "--config", &config, "other.txt"])
        .assert(
            1,
            &[],
            &["error: other.txt: the file is not an unblame recording"],
        );
    test.unblame(&["judge", "--config", &config, "missing.unblame"])
        .assert(
            1,
            &[],
            &["error: missing.unblame: could not read the recording"],
        );
    let config = test.config(
        "no-old.conf",
        "entry = shop\n[stock]\nnew = unblame-demo stock v2\naddress = printed\n\
         [payment]\nnew = unblame-demo payment v2\naddress = printed\n\
         [shop]\nnew = unblame-demo shop v2 {stock} {payment}\naddress = printed\n",
    );
    test.unblame(&["judge", "--config", &config, recording]).assert(
        1,
        &[],
        &["error: no-old.conf: no service has an `old` command, so there is no change to test."],
    );
    test.assert_clean();
}

#[test]
fn the_exit_codes_and_the_help() {
    let test = Test::new("help");
    test.unblame(&["judge", "--help"]).assert(
        0,
        &[
            "unblame judge [--config <file>] [--replays <n>] [--json] <recording>",
            "  0   Done, and no problem found. For judge: a cause was found",
            "  1   A problem with the config file, the recording or a service",
            "  2   A wrong command line",
            "  3   judge found no cause",
        ],
        &[],
    );
    test.unblame(&["judge"]).assert(
        2,
        &[],
        &["judge needs the file of a recording", "unblame --help"],
    );
    test.unblame(&["judge", "a", "--replays", "0"]).assert(
        2,
        &[],
        &["--replays must be a number from 1 to 100, not `0`"],
    );
    test.unblame(&["judge", "a.unblame"])
        .assert(1, &[], &["error: cannot read unblame.conf"]);
    test.assert_clean();
}

#[test]
fn nothing_is_left_when_unblame_is_killed_while_judging() {
    let test = Test::new("kill");
    let recording = test.record();
    let config = test.config("demo.conf", &demo_conf());
    let mut unblame = test
        .command(
            Path::new(UNBLAME),
            &["judge", "--config", &config, "--replays", "100", recording],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // unblame, the guard and the three services of a copy.
    assert!(
        wait_until(Duration::from_secs(20), || test.left().len() >= 5),
        "{:?}",
        test.left()
    );
    unblame.kill().unwrap();
    unblame.wait().unwrap();
    test.assert_clean();
}
