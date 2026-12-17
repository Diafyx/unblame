//! Records the story with the real program, then replays it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const DEMO: &str = env!("CARGO_BIN_EXE_unblame-demo");

/// Records the story. Every test has its own file, because tests run at the
/// same time.
fn record(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    // It may be there from an earlier run.
    let _ = fs::remove_file(&path);
    let output = Command::new(DEMO)
        .arg("record")
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    path
}

fn run_replay(recording: &Path, changes: &[&str]) -> Output {
    Command::new(DEMO)
        .arg("replay")
        .arg(recording)
        .args(changes)
        .output()
        .unwrap()
}

/// Replays with some versions changed and returns what the program prints.
fn replay(recording: &Path, changes: &[&str]) -> String {
    let output = run_replay(recording, changes);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn the_same_versions_show_the_same_failures_every_time() {
    let recording = record("same-versions.unblame");
    let before = fs::read(&recording).unwrap();
    let expected = "\
Replay with shop v2, stock v2, payment v2
  order 1: 200 order placed, thank you  (same)
  order 2: 200 order placed, thank you  (same)
  order 3: 502 order failed  (same)
  order 4: 200 order placed, thank you  (same)
  order 5: 200 order placed, thank you  (same)
  order 6: 502 order failed  (same)
  2 of 6 orders failed in the recording, 2 in the replay
";
    for _ in 0..2 {
        assert_eq!(replay(&recording, &[]), expected);
    }
    assert_eq!(fs::read(&recording).unwrap(), before);
}

#[test]
fn other_versions_show_what_is_different() {
    let recording = record("other-versions.unblame");

    // The planted bug is in payment v2, so without it every order works.
    let expected = "\
Replay with shop v2, stock v2, payment v1
  order 1: 200 order placed, thank you  (same)
  order 2: 200 order placed, thank you  (same)
  order 3: 502 order failed  ->  200 order placed, thank you
  order 4: 200 order placed, thank you  (same)
  order 5: 200 order placed, thank you  (same)
  order 6: 502 order failed  ->  200 order placed, thank you
  2 of 6 orders failed in the recording, 0 in the replay
";
    assert_eq!(replay(&recording, &["payment=v1"]), expected);

    // The old shop has another message, but the same orders fail.
    let expected = "\
Replay with shop v1, stock v2, payment v2
  order 1: 200 order placed, thank you  ->  200 order placed
  order 2: 200 order placed, thank you  ->  200 order placed
  order 3: 502 order failed  (same)
  order 4: 200 order placed, thank you  ->  200 order placed
  order 5: 200 order placed, thank you  ->  200 order placed
  order 6: 502 order failed  (same)
  2 of 6 orders failed in the recording, 2 in the replay
";
    assert_eq!(replay(&recording, &["shop=v1"]), expected);

    // Several changes at once.
    let text = replay(&recording, &["stock=v1", "payment=v1"]);
    assert!(text.starts_with("Replay with shop v2, stock v1, payment v1\n"));
    assert!(text.ends_with("recording, 0 in the replay\n"), "{text}");
}

#[test]
fn a_recording_that_cannot_be_read_is_an_error() {
    let recording = record("cut-off.unblame");
    let bytes = fs::read(&recording).unwrap();
    fs::write(&recording, &bytes[..bytes.len() - 1]).unwrap();
    let missing = recording.with_file_name("missing.unblame");
    for (path, reason) in [
        (recording, "the recording is cut off"),
        (missing, "could not read the recording"),
    ] {
        let output = run_replay(&path, &[]);
        assert!(!output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(reason), "{error}");
    }
}
