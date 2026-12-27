//! Runs the real program and checks that it names the right cause.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use unblame_http::{Request, Response};
use unblame_record::Recorder;

const REPORT: &str = "\
Undoing one update at a time
2 of 6 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  shop v2: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  stock v2: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  payment v2: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)
The cause is payment v2.
";

/// A path for a new recording. Every test has its own, because tests run at
/// the same time.
fn new_path(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    // It may be there from an earlier run.
    let _ = fs::remove_file(&path);
    path
}

fn demo(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_unblame-demo"))
        .args(args)
        .output()
        .unwrap()
}

/// Runs the program and returns what it prints.
fn text(args: &[&str]) -> String {
    let output = demo(args);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
    String::from_utf8(output.stdout).unwrap()
}

/// Records one order at a shop that always gives the same reply.
fn record_one_order(path: &Path, status: u16) {
    let shop = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = shop.local_addr().unwrap();
    thread::spawn(move || unblame_http::serve(&shop, move |_| Response::new(status, "")));
    let recorder = Recorder::create(path).unwrap();
    let address = recorder.watch("shop", address).unwrap();
    let order = Request::post("/order", "item=pen&quantity=1").with_header("x-order-id", "1");
    unblame_http::send(address, &order).unwrap();
    assert_eq!(recorder.finish().unwrap(), 1);
}

#[test]
fn one_command_plays_the_story_and_names_the_cause() {
    // The recording goes to the temporary folder, and is gone afterwards.
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("one-command");
    // It may be there from an earlier run.
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir(&folder).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_unblame-demo"))
        .env("TMPDIR", &folder)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let (story, report) = text.split_once("\n\nUndoing").unwrap();
    assert!(story.ends_with("  2 of 6 orders failed"), "{text}");
    assert_eq!(format!("Undoing{report}"), REPORT);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn a_recording_can_be_judged_again_and_again() {
    let path = new_path("judged.unblame");
    let file = path.to_str().unwrap();
    text(&["record", file]);
    let before = fs::read(&path).unwrap();
    for _ in 0..2 {
        assert_eq!(text(&["judge", file]), REPORT);
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn a_failure_that_does_not_come_back_gives_no_cause() {
    // This order failed for a reason that is not in any of the services.
    let path = new_path("not-again.unblame");
    record_one_order(&path, 502);
    let expected = "\
Undoing one update at a time
1 of 1 recorded requests failed.
With nothing undone, 1 of 1 requests do not get the recorded status.
  shop v2: cannot tell
  stock v2: cannot tell
  payment v2: cannot tell
A change can be tested only if every replay with nothing undone matches the recording.
";
    assert_eq!(text(&["judge", path.to_str().unwrap()]), expected);
}

#[test]
fn a_recording_without_a_failure_is_an_error() {
    let path = new_path("no-failure.unblame");
    record_one_order(&path, 200);
    let output = demo(&["judge", path.to_str().unwrap()]);
    assert!(!output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "error: the recording has no failed request to shop\n"
    );
}
