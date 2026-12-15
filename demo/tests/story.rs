//! Runs the real program and checks the story it tells.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const DEMO: &str = env!("CARGO_BIN_EXE_unblame-demo");

/// One order in the output: the amount in cents, the status and the message.
fn orders(text: &str) -> Vec<(u64, &str, &str)> {
    text.lines()
        .filter(|line| line.starts_with("  order "))
        .map(|line| {
            let (_, rest) = line.split_once('$').unwrap();
            let (amount, rest) = rest.split_once("  ").unwrap();
            let (status, message) = rest.split_once("  ").unwrap();
            let cents = amount.trim().replace('.', "").parse().unwrap();
            (cents, status, message)
        })
        .collect()
}

#[test]
fn every_order_works_before_the_updates_and_only_large_ones_fail_after() {
    let output = Command::new(DEMO).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{text}");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
    let (before, after) = text.split_once("After the updates").unwrap();

    assert!(before.contains("  0 of 6 orders failed\n"), "{text}");
    assert_eq!(orders(before).len(), 6, "{text}");
    for (_, status, message) in orders(before) {
        assert_eq!((status, message), ("200", "order placed"), "{text}");
    }

    assert!(after.contains("  2 of 6 orders failed\n"), "{text}");
    assert_eq!(orders(after).len(), 6, "{text}");
    for (cents, status, message) in orders(after) {
        // The customer is not told which service failed.
        let expected = if cents > 65_535 {
            ("502", "order failed")
        } else {
            ("200", "order placed, thank you")
        };
        assert_eq!((status, message), expected, "{text}");
    }
}

#[test]
fn no_service_is_left_when_the_story_is_killed() {
    let mut story = Command::new(DEMO)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The first order is printed while all three services are running.
    let mut output = BufReader::new(story.stdout.take().unwrap()).lines();
    assert!(output.nth(1).unwrap().unwrap().contains("order 1:"));
    story.kill().unwrap();
    story.wait().unwrap();

    // The services share the story's standard error, so it ends only when the
    // last of them is gone.
    let mut errors = story.stderr.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(errors.read_to_end(&mut Vec::new())));
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("a service is still running")
        .unwrap();
}

#[test]
fn a_service_stops_when_its_input_closes() {
    let mut service = Command::new(DEMO)
        .args(["stock", "v1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(service.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    assert!(address.starts_with("127.0.0.1:"), "{address}");
    assert!(service.try_wait().unwrap().is_none(), "it stopped too soon");

    drop(service.stdin.take());
    let status = (0..1000).find_map(|_| {
        thread::sleep(Duration::from_millis(10));
        service.try_wait().unwrap()
    });
    // If it did not stop, do not leave it behind.
    let _ = service.kill();
    let _ = service.wait();
    assert!(status.expect("the service is still running").success());
}
