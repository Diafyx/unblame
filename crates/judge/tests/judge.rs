//! Judges small recordings against services that run in the test.

use std::cell::RefCell;
use std::io::{self, BufReader, ErrorKind};
use std::net::{SocketAddr, TcpListener};
use std::thread;
use unblame_http::{Request, Response};
use unblame_judge::Verdict::{CannotTell, Confirmed, RuledOut};
use unblame_judge::{Report, Verdict, judge};
use unblame_record::Exchange;

const CHANGES: [&str; 3] = ["shop", "stock", "payment"];

/// In these tests, a status of 0 means that there is no reply.
const NO_REPLY: u16 = 0;

/// One request for each status, to `/0`, `/1` and so on.
fn recording(statuses: &[u16]) -> Vec<Exchange> {
    (0..)
        .zip(statuses)
        .map(|(number, &status)| Exchange {
            service: "shop".to_owned(),
            start: number,
            end: number + 1,
            request: Request::new("GET", &format!("/{number}")),
            reply: match status {
                NO_REPLY => Err("connection reset".to_owned()),
                _ => Ok(Response::new(status, "then")),
            },
        })
        .collect()
}

/// Starts a service that gives the request to `/0` the first status, and so on.
fn service(statuses: &'static [u16]) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = unblame_http::read_request(&mut BufReader::new(&stream)).unwrap();
            let number: usize = request.path[1..].parse().unwrap();
            // Without a reply, the connection just closes.
            if statuses[number] != NO_REPLY {
                let response = Response::new(statuses[number], "now");
                unblame_http::write_response(&mut stream, &response, "GET").unwrap();
            }
        }
    });
    Ok(address)
}

/// Judges three changes. `nothing` has the statuses with nothing undone, and
/// `undone` has those with each of the changes undone.
fn report(recorded: &[u16], nothing: &'static [u16], undone: [&'static [u16]; 3]) -> Report {
    judge(&recording(recorded), "shop", &CHANGES, |change| {
        let statuses = change.map_or(nothing, |change| {
            undone[CHANGES.iter().position(|name| name == change).unwrap()]
        });
        Ok((service(statuses)?, ()))
    })
    .unwrap()
}

/// The verdict, the fixed requests and the new problems for each change.
fn results(report: &Report) -> Vec<(Verdict, usize, usize)> {
    let names: Vec<_> = report.results.iter().map(|one| &*one.change).collect();
    assert_eq!(names, CHANGES);
    report
        .results
        .iter()
        .map(|one| (one.verdict, one.fixed, one.new_problems))
        .collect()
}

#[test]
fn the_change_that_fixes_every_failure_is_the_cause() {
    let same: &[u16] = &[200, 502, 404, 502];
    let report = report(same, same, [same, same, &[200, 200, 404, 200]]);
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (RuledOut, 0, 0), (Confirmed, 2, 0)]
    );
    assert_eq!(report.causes(), ["payment"]);
    assert_eq!(
        report.to_string(),
        "\
2 of 4 recorded requests failed.
With nothing undone, the same requests fail again.
  shop: ruled out, undoing it fixes 0 of 2 failed requests
  stock: ruled out, undoing it fixes 0 of 2 failed requests
  payment: confirmed by replay, undoing it fixes 2 of 2 failed requests
The cause is payment."
    );
}

#[test]
fn nothing_is_tested_if_the_first_replay_does_not_match() {
    let cases: [(&'static [u16], usize); 6] = [
        // The failure is gone, is only partly there, or is another one.
        (&[200, 200, 200], 2),
        (&[200, 502, 200], 1),
        (&[200, 500, 502], 1),
        (&[200, 502, NO_REPLY], 1),
        // The failure is there, but something else is not the same.
        (&[409, 502, 502], 1),
        (&[502, 502, 502], 1),
    ];
    for (nothing, mismatches) in cases {
        // Undoing any change would look like a fix.
        let report = report(&[200, 502, 502], nothing, [&[200, 200, 200]; 3]);
        assert_eq!(report.mismatches, mismatches, "{nothing:?}");
        assert_eq!(results(&report), [(CannotTell, 0, 0); 3], "{nothing:?}");
        assert_eq!(report.causes(), [""; 0]);
        assert_eq!(
            report.to_string(),
            format!(
                "\
2 of 3 recorded requests failed.
With nothing undone, {mismatches} of 3 requests do not get the recorded status.
  shop: cannot tell
  stock: cannot tell
  payment: cannot tell
A change can be tested only if the first replay matches the recording."
            )
        );
    }
}

#[test]
fn a_change_that_fixes_only_some_failures_is_not_the_whole_cause() {
    let same: &[u16] = &[502, 502, 502];
    let report = report(same, same, [same, &[200, 502, 502], &[502, 200, 200]]);
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (Confirmed, 1, 0), (Confirmed, 2, 0)]
    );
    assert_eq!(report.causes(), [""; 0]);
    assert_eq!(
        report.to_string(),
        "\
3 of 3 recorded requests failed.
With nothing undone, the same requests fail again.
  shop: ruled out, undoing it fixes 0 of 3 failed requests
  stock: confirmed by replay, undoing it fixes 1 of 3 failed requests
  payment: confirmed by replay, undoing it fixes 2 of 3 failed requests
No single change fixes every failed request. Several changes may cause the failure together, or the cause is not listed."
    );
}

#[test]
fn the_report_says_when_no_single_change_fixes_the_failure() {
    let same: &[u16] = &[200, 502];
    let report = report(same, same, [same; 3]);
    assert_eq!(results(&report), [(RuledOut, 0, 0); 3]);
    assert_eq!(report.causes(), [""; 0]);
    let text = report.to_string();
    assert!(
        text.contains("\nNo single change fixes every failed request."),
        "{text}"
    );
}

#[test]
fn every_change_that_is_enough_on_its_own_is_named() {
    let same: &[u16] = &[200, 502];
    let works: &[u16] = &[200, 200];
    let report = report(same, same, [works, same, works]);
    assert_eq!(report.causes(), ["shop", "payment"]);
    let text = report.to_string();
    assert!(
        text.ends_with("\nUndoing any one of these fixes every failed request: shop, payment."),
        "{text}"
    );
}

#[test]
fn a_new_problem_is_reported_and_never_rules_a_change_out() {
    let same: &[u16] = &[200, 502];
    let undone: [&'static [u16]; 3] = [
        // The whole copy is broken, so the old failure may be hidden.
        &[502, 502],
        // Refused, so it may never have reached the part that fails.
        &[200, 404],
        // The failure is fixed, but the other request is worse.
        &[NO_REPLY, 200],
    ];
    let report = report(same, same, undone);
    assert_eq!(
        results(&report),
        [(CannotTell, 0, 1), (CannotTell, 0, 1), (Confirmed, 1, 1)]
    );
    let text = report.to_string();
    for start in [
        "shop: cannot tell, undoing it fixes 0",
        "stock: cannot tell, undoing it fixes 0",
        "payment: confirmed by replay, undoing it fixes 1",
    ] {
        let line = format!(
            "\n  {start} of 1 failed requests, but 1 of 2 requests go wrong in a new way\n"
        );
        assert!(text.contains(&line), "{text}");
    }
}

#[test]
fn a_missing_reply_is_a_failure_that_can_be_tested() {
    let same: &[u16] = &[200, NO_REPLY];
    // Any status below 400 works, even if it is not the same as before.
    let report = report(same, same, [same, &[200, 500], &[201, 302]]);
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (CannotTell, 0, 1), (Confirmed, 1, 0)]
    );
}

/// Writes down when a copy stops.
struct Running<'a>(&'a RefCell<Vec<String>>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().push("stop".to_owned());
    }
}

/// Judges one failed request, and returns when each copy started and stopped.
fn copies(statuses: &'static [u16]) -> Vec<String> {
    let log = RefCell::new(Vec::new());
    judge(&recording(&[502]), "shop", &CHANGES, |change| {
        log.borrow_mut().push(format!("start {change:?}"));
        Ok((service(statuses)?, Running(&log)))
    })
    .unwrap();
    log.into_inner()
}

#[test]
fn every_replay_has_its_own_copy_with_at_most_one_change_undone() {
    assert_eq!(
        copies(&[502]),
        [
            "start None",
            "stop",
            "start Some(\"shop\")",
            "stop",
            "start Some(\"stock\")",
            "stop",
            "start Some(\"payment\")",
            "stop"
        ]
    );
    // Without the failure there is nothing more to learn.
    assert_eq!(copies(&[200]), ["start None", "stop"]);
}

#[test]
fn nothing_starts_without_a_failure_and_a_change_to_test() {
    let mut other_service = recording(&[502]);
    other_service[0].service = "stock".to_owned();
    let no_failure = "the recording has no failed request to shop";
    for (recording, changes, message) in [
        (recording(&[200, 404]), &CHANGES[..], no_failure),
        (other_service, &CHANGES, no_failure),
        (recording(&[502]), &[], "there are no changes to test"),
    ] {
        let error = judge(&recording, "shop", changes, |_| -> io::Result<(_, ())> {
            panic!("a copy was started")
        })
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn a_copy_that_does_not_start_is_an_error() {
    let error = judge(&recording(&[502]), "shop", &CHANGES, |change| {
        if change == Some(&"stock") {
            return Err(io::Error::other("stock v1 did not start"));
        }
        Ok((service(&[502])?, ()))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "stock v1 did not start");
}
