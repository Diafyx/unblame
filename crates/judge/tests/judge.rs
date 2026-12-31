//! Judges small recordings against services that run in the test.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, BufReader, ErrorKind};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use unblame_http::{Request, Response};
use unblame_judge::Verdict::{CannotTell, Confirmed, RuledOut};
use unblame_judge::{DEFAULT_TIMES, Report, Verdict, judge, judge_with_timeout};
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

/// Starts a service that gives the request to `/0` the status `status(0)`, and
/// so on.
fn serve(status: impl Fn(usize) -> u16 + Send + 'static) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = unblame_http::read_request(&mut BufReader::new(&stream)).unwrap();
            let status = status(request.path[1..].parse().unwrap());
            // Without a reply, the connection just closes.
            if status != NO_REPLY {
                let response = Response::new(status, "now");
                unblame_http::write_response(&mut stream, &response, "GET").unwrap();
            }
        }
    });
    Ok(address)
}

/// Starts a service that gives the request to `/0` the first status, and so on.
fn service(statuses: &'static [u16]) -> io::Result<SocketAddr> {
    serve(|number| statuses[number])
}

/// Judges three changes. `nothing` has the statuses with nothing undone, and
/// `undone` has those with each of the changes undone. With several of them
/// undone together, the statuses are those with nothing undone.
fn report(recorded: &[u16], nothing: &'static [u16], undone: [&'static [u16]; 3]) -> Report {
    report_together(recorded, nothing, undone, nothing)
}

/// Like [`report`], with `together` as the statuses with all three changes
/// undone together. With two of them, they are those with nothing undone.
fn report_together(
    recorded: &[u16],
    nothing: &'static [u16],
    undone: [&'static [u16]; 3],
    together: &'static [u16],
) -> Report {
    report_sets(recorded, nothing, undone, move |changes| {
        if changes.len() == CHANGES.len() {
            together
        } else {
            nothing
        }
    })
}

/// Like [`report`], with `set` giving the statuses from the changes undone
/// together.
fn report_sets(
    recorded: &[u16],
    nothing: &'static [u16],
    undone: [&'static [u16]; 3],
    set: impl Fn(&[&str]) -> &'static [u16],
) -> Report {
    judge(
        &recording(recorded),
        "shop",
        &CHANGES,
        DEFAULT_TIMES,
        |changes| {
            let statuses = match changes {
                [] => nothing,
                [change] => undone[CHANGES.iter().position(|name| name == *change).unwrap()],
                _ => set(&changes.iter().map(|change| **change).collect::<Vec<_>>()),
            };
            Ok((service(statuses)?, ()))
        },
    )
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
With nothing undone, the same requests fail again (3 replays).
  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  stock: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  payment: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)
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
        assert_eq!(report.baseline, 1, "{nothing:?}");
        assert_eq!(results(&report), [(CannotTell, 0, 0); 3], "{nothing:?}");
        assert!(report.results.iter().all(|one| one.replays == 0));
        assert!(!report.unstable());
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
A change can be tested only if every replay with nothing undone matches the recording."
            )
        );
    }
}

#[test]
fn changes_that_each_break_other_requests_are_named_together() {
    // Stock breaks the first request, and payment the other two.
    let same: &[u16] = &[502, 502, 502];
    let undone: [&'static [u16]; 3] = [same, &[200, 502, 502], &[502, 200, 200]];
    let report = report_sets(same, same, undone, |changes| {
        let stock = changes.contains(&"stock");
        let payment = changes.contains(&"payment");
        match (stock, payment) {
            (true, true) => &[200, 200, 200],
            (true, false) => &[200, 502, 502],
            (false, true) => &[502, 200, 200],
            (false, false) => &[502, 502, 502],
        }
    });
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (Confirmed, 1, 0), (Confirmed, 2, 0)]
    );
    assert_eq!(report.causes(), [""; 0]);
    assert_eq!(report.needed, ["stock", "payment"]);
    assert!(report.found());
    // The changes that fixed part of it on their own are tried first, so
    // one set is enough.
    assert_eq!(report.sets.len(), 1);
    assert_eq!(
        report.to_string(),
        "\
3 of 3 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  shop: ruled out, undoing it fixes 0 of 3 failed requests (3 replays)
  stock: confirmed by replay, undoing it fixes 1 of 3 failed requests (3 replays)
  payment: confirmed by replay, undoing it fixes 2 of 3 failed requests (3 replays)
  all changes together: confirmed by replay, undoing them fixes 3 of 3 failed requests (3 replays)
  stock and payment together: confirmed by replay, undoing them fixes 3 of 3 failed requests (3 replays)
The cause is stock and payment together: undoing both fixes every failed request."
    );
}

#[test]
fn changes_that_each_break_the_same_requests_are_named_together() {
    // Shop and payment each break the request on their own, so undoing only
    // one of them fixes nothing.
    let same: &[u16] = &[200, 502];
    let report = report_sets(same, same, [same; 3], |changes| {
        if changes.contains(&"shop") && changes.contains(&"payment") {
            &[200, 200]
        } else {
            same
        }
    });
    assert_eq!(results(&report), [(RuledOut, 0, 0); 3]);
    assert_eq!(report.causes(), [""; 0]);
    let together = report.together.as_ref().unwrap();
    assert_eq!(together.change, "shop, stock, payment");
    assert_eq!(
        (together.verdict, together.fixed, together.new_problems),
        (Confirmed, 1, 0)
    );
    assert_eq!(
        (together.replays, together.unstable),
        (DEFAULT_TIMES, false)
    );
    // Leaving out shop breaks it again, leaving out stock does not, and a
    // set of one is never tried again.
    let sets: Vec<_> = report.sets.iter().map(|set| set.changes.clone()).collect();
    assert_eq!(sets, [["stock", "payment"], ["shop", "payment"]]);
    assert_eq!(report.sets[1].tested.change, "shop, payment");
    assert_eq!(report.needed, ["shop", "payment"]);
    assert!(report.found());
    assert!(!report.unstable());
    let text = report.to_string();
    assert!(
        text.ends_with(
            "\n  all changes together: confirmed by replay, undoing them fixes 1 of 1 failed requests (3 replays)\n\
             \x20 stock and payment together: ruled out, undoing them fixes 0 of 1 failed requests (3 replays)\n\
             \x20 shop and payment together: confirmed by replay, undoing them fixes 1 of 1 failed requests (3 replays)\n\
             The cause is shop and payment together: undoing both fixes every failed request."
        ),
        "{text}"
    );
}

#[test]
fn the_report_says_when_no_listed_change_is_the_cause() {
    // The request fails with the old version of every service too.
    let same: &[u16] = &[200, 502];
    let report = report(same, same, [same; 3]);
    assert_eq!(results(&report), [(RuledOut, 0, 0); 3]);
    let together = report.together.as_ref().unwrap();
    assert_eq!((together.verdict, together.fixed), (RuledOut, 0));
    assert_eq!(report.causes(), [""; 0]);
    let text = report.to_string();
    assert!(
        text.ends_with(
            "\n  all changes together: ruled out, undoing them fixes 0 of 1 failed requests (3 replays)\n\
             Undoing all the changes together fixes none of the failed requests either, \
             so none of the listed changes caused them. The cause is not in the list, \
             such as a change of data or of a service without an `old` command."
        ),
        "{text}"
    );
}

#[test]
fn undoing_all_the_changes_names_no_cause_if_it_is_not_a_clean_fix() {
    let same: &[u16] = &[200, 502, 502];
    let cases: [(&'static [u16], &str); 3] = [
        // Only one of the two failed requests works.
        (
            &[200, 200, 502],
            "confirmed by replay, undoing them fixes 1 of 2 failed requests (3 replays)",
        ),
        // Both work, but the request that worked now fails.
        (
            &[500, 200, 200],
            "confirmed by replay, undoing them fixes 2 of 2 failed requests, \
             but 1 of 3 requests go wrong in a new way (3 replays)",
        ),
        // Nothing works, and a failed request is now refused.
        (
            &[200, 404, 502],
            "cannot tell, undoing them fixes 0 of 2 failed requests, \
             but 1 of 3 requests go wrong in a new way (3 replays)",
        ),
    ];
    for (together, line) in cases {
        let report = report_together(same, same, [same; 3], together);
        assert_eq!(report.causes(), [""; 0]);
        let text = report.to_string();
        assert!(
            text.ends_with(&format!(
                "\n  all changes together: {line}\n\
                 No single change fixes every failed request. \
                 Several changes may cause the failure together, or the cause is not listed."
            )),
            "{together:?}\n{text}"
        );
    }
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
            "\n  {start} of 1 failed requests, but 1 of 2 requests go wrong in a new way (3 replays)\n"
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
/// `statuses` gives the statuses of a copy from the changes undone in it.
fn copies(statuses: impl Fn(&[&&str]) -> &'static [u16], times: usize) -> Vec<String> {
    let log = RefCell::new(Vec::new());
    judge(&recording(&[502]), "shop", &CHANGES, times, |changes| {
        log.borrow_mut().push(format!("start {changes:?}"));
        Ok((service(statuses(changes))?, Running(&log)))
    })
    .unwrap();
    log.into_inner()
}

/// The copies of [`copies`], each started `times` times.
fn expected(copies: &[&str], times: usize) -> Vec<String> {
    copies
        .iter()
        .flat_map(|changes| {
            let start = format!("start {changes}");
            (0..times).flat_map(move |_| [start.clone(), "stop".to_owned()])
        })
        .collect()
}

#[test]
fn every_replay_has_its_own_copy_with_at_most_one_change_undone() {
    // Undoing payment fixes the failure, so all three changes are never
    // undone together.
    let payment = |changes: &[&&str]| -> &'static [u16] {
        if changes == [&"payment"] {
            &[200]
        } else {
            &[502]
        }
    };
    let alone = ["[]", "[\"shop\"]", "[\"stock\"]", "[\"payment\"]"];
    for times in [1, 2] {
        assert_eq!(copies(payment, times), expected(&alone, times));
    }
    // Without the failure there is nothing more to learn.
    for times in [1, 2, DEFAULT_TIMES] {
        assert_eq!(copies(|_| &[200], times), ["start []", "stop"]);
    }
}

#[test]
fn every_change_is_undone_together_only_if_no_single_one_is_the_cause() {
    let all = [
        "[]",
        "[\"shop\"]",
        "[\"stock\"]",
        "[\"payment\"]",
        "[\"shop\", \"stock\", \"payment\"]",
    ];
    for times in [1, 2] {
        assert_eq!(copies(|_| &[502], times), expected(&all, times));
    }
}

#[test]
fn nothing_starts_without_a_failure_and_a_change_to_test() {
    let mut other_service = recording(&[502]);
    other_service[0].service = "stock".to_owned();
    let no_failure = "the recording has no failed request to shop";
    let no_times = "the number of replays must be at least 1";
    for (recording, changes, times, message) in [
        (
            recording(&[200, 404]),
            &CHANGES[..],
            DEFAULT_TIMES,
            no_failure,
        ),
        (other_service, &CHANGES, DEFAULT_TIMES, no_failure),
        (
            recording(&[502]),
            &[],
            DEFAULT_TIMES,
            "there are no changes to test",
        ),
        (recording(&[502]), &CHANGES, 0, no_times),
    ] {
        let error = judge(
            &recording,
            "shop",
            changes,
            times,
            |_| -> io::Result<(_, ())> { panic!("a copy was started") },
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn a_copy_with_nothing_undone_that_does_not_start_is_an_error() {
    let mut starts = 0;
    let error = judge(
        &recording(&[502]),
        "shop",
        &CHANGES,
        DEFAULT_TIMES,
        |_| -> io::Result<(SocketAddr, ())> {
            starts += 1;
            Err(io::Error::other("shop v2 did not start"))
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "shop v2 did not start");
    assert_eq!(starts, 1, "nothing else is tried");
}

#[test]
fn a_change_whose_copy_does_not_start_cannot_be_told_and_the_rest_are_tested() {
    // Stock's copy never starts. Payment's copy starts once, then fails.
    let starts = RefCell::new(Vec::new());
    let report = judge(
        &recording(&[200, 502]),
        "shop",
        &CHANGES,
        DEFAULT_TIMES,
        |change| {
            starts
                .borrow_mut()
                .push(change.first().map(|change| **change));
            let payment_starts = starts
                .borrow()
                .iter()
                .filter(|start| **start == Some("payment"))
                .count();
            match *change {
                [&"stock"] => Err(io::Error::other(
                    "stock did not start (exit status: 3).\nThe last lines it printed:\n  | no",
                )),
                [&"payment"] if payment_starts > 1 => {
                    Err(io::Error::other("payment did not start"))
                }
                [&"payment"] => Ok((service(&[200, 200])?, ())),
                _ => Ok((service(&[200, 502])?, ())),
            }
        },
    )
    .unwrap();
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (CannotTell, 0, 0), (CannotTell, 1, 0)]
    );
    let stock = &report.results[1];
    assert_eq!(stock.replays, 0);
    assert!(!stock.unstable);
    assert_eq!(
        stock.not_started.as_deref(),
        Some("stock did not start (exit status: 3).\nThe last lines it printed:\n  | no")
    );
    assert_eq!(report.results[2].replays, 1);
    assert_eq!(
        report.results[2].not_started.as_deref(),
        Some("payment did not start")
    );
    assert_eq!(report.results[0].not_started, None);
    assert_eq!(report.causes(), [] as [&str; 0]);
    assert!(!report.unstable());
    // Shop is still tested all three times, after stock failed.
    let shop = starts
        .borrow()
        .iter()
        .filter(|start| **start == Some("shop"))
        .count();
    assert_eq!(shop, DEFAULT_TIMES);
    assert_eq!(
        report.to_string(),
        "\
1 of 2 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  shop: ruled out, undoing it fixes 0 of 1 failed requests (3 replays)
  stock: cannot tell, because a copy with it undone did not start: stock did not start (exit status: 3).
  payment: cannot tell, because a copy with it undone did not start: payment did not start
No change that could be tested fixes every failed request. \
The cause may be a change that could not be tested."
    );
}

#[test]
fn a_cause_is_still_named_when_another_change_cannot_be_tested() {
    let report = judge(
        &recording(&[502]),
        "shop",
        &CHANGES,
        DEFAULT_TIMES,
        |change| match *change {
            [&"stock"] => Err(io::Error::other("stock did not start")),
            [&"payment"] => Ok((service(&[200])?, ())),
            _ => Ok((service(&[502])?, ())),
        },
    )
    .unwrap();
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (CannotTell, 0, 0), (Confirmed, 1, 0)]
    );
    assert_eq!(report.causes(), ["payment"]);
    assert!(report.to_string().ends_with("The cause is payment."));
}

/// A copy of the services, as the tests below see it.
#[derive(Clone, Copy)]
struct Started {
    /// The change that is undone in it, `all` when every change is.
    undone: Option<&'static str>,
    /// How many copies with the same change undone started before it.
    nth: usize,
    /// How many copies started before it.
    number: usize,
}

/// Judges three changes, replaying `times` times. `status` gives the status of
/// a request from the copy it goes to and its number.
fn flaky(
    recorded: &[u16],
    times: usize,
    status: impl Fn(Started, usize) -> u16 + Send + Sync + 'static,
) -> Report {
    let status = Arc::new(status);
    let mut started = HashMap::new();
    let mut number = 0;
    judge(&recording(recorded), "shop", &CHANGES, times, |undone| {
        let undone = match undone {
            [] => None,
            [change] => Some(**change),
            _ => Some("all"),
        };
        let nth = started.entry(undone).or_insert(0);
        let copy = Started {
            undone,
            nth: *nth,
            number,
        };
        *nth += 1;
        number += 1;
        let status = Arc::clone(&status);
        Ok((serve(move |request| status(copy, request))?, ()))
    })
    .unwrap()
}

#[test]
fn a_change_is_judged_only_if_every_replay_agrees() {
    // Undoing payment fixes the failure in the first two replays only, and
    // undoing stock fixes it only in the second one.
    let report = flaky(&[200, 502], 3, |copy, request| {
        let fixed = match copy.undone {
            Some("payment") => copy.nth < 2,
            Some("stock") => copy.nth == 1,
            _ => false,
        };
        if request == 0 || fixed { 200 } else { 502 }
    });
    assert_eq!(
        results(&report),
        [(RuledOut, 0, 0), (CannotTell, 0, 0), (CannotTell, 0, 0)]
    );
    let replays: Vec<_> = report.results.iter().map(|one| one.replays).collect();
    let unstable: Vec<_> = report.results.iter().map(|one| one.unstable).collect();
    // A change is not replayed again once two replays of it do not agree.
    assert_eq!(replays, [3, 2, 3]);
    assert_eq!(unstable, [false, true, true]);
    assert!(report.unstable());
    assert_eq!(report.causes(), [""; 0]);
    assert_eq!(
        report.to_string(),
        "\
1 of 2 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  shop: ruled out, undoing it fixes 0 of 1 failed requests (3 replays)
  stock: cannot tell, the replays do not agree, so the failure is unstable (2 replays)
  payment: cannot tell, the replays do not agree, so the failure is unstable (3 replays)
No cause is named, because the failure is unstable."
    );
}

#[test]
fn a_new_problem_in_one_replay_is_unstable_too() {
    // Undoing payment always fixes the failure, but breaks the other request
    // in the last replay.
    let report = flaky(&[200, 502], 3, |copy, request| {
        match (copy.undone, request) {
            (Some("payment"), 0) if copy.nth == 2 => 500,
            (Some("payment"), _) | (_, 0) => 200,
            _ => 502,
        }
    });
    let payment = &report.results[2];
    assert_eq!(
        (payment.verdict, payment.fixed, payment.new_problems),
        (CannotTell, 1, 1)
    );
    assert_eq!((payment.replays, payment.unstable), (3, true));
    assert_eq!(report.causes(), [""; 0]);
}

#[test]
fn a_failure_that_comes_and_goes_with_nothing_undone_tests_no_change() {
    // The failure comes back in the first two replays, and not in the third.
    let report = flaky(&[200, 502, 502], 3, |copy, request| {
        if request == 0 || (copy.undone.is_none() && copy.nth == 2) {
            200
        } else {
            502
        }
    });
    assert_eq!((report.baseline, report.mismatches), (3, 2));
    assert_eq!(results(&report), [(CannotTell, 0, 0); 3]);
    assert!(report.results.iter().all(|one| one.replays == 0));
    assert!(report.unstable());
    assert_eq!(
        report.to_string(),
        "\
2 of 3 recorded requests failed.
With nothing undone, 2 of 3 requests do not get the recorded status in replay 3. An earlier replay matched, so the failure is unstable.
  shop: cannot tell
  stock: cannot tell
  payment: cannot tell
A change can be tested only if every replay with nothing undone matches the recording."
    );
}

/// Decides if the failure is there, from the copy, the request and the number
/// of requests in each replay. It gives a count, and the failure is there
/// every second time, or nothing, and the failure is always there.
type Count = fn(Started, usize, usize) -> Option<usize>;

#[test]
fn a_service_that_fails_every_second_time_never_names_a_cause() {
    let cases: [(&str, Count); 4] = [
        // Every second request fails, counted over all copies, as if the
        // services kept their state outside the copy.
        ("request", |copy, request, size| {
            Some(copy.number * size + request)
        }),
        // Every second copy fails, whatever is undone.
        ("copy", |copy, _, _| Some(copy.number)),
        // With any change undone, every second copy fails.
        ("undone", |copy, _, _| copy.undone.map(|_| copy.nth)),
        // With payment undone, every second copy fails.
        ("payment", |copy, _, _| {
            (copy.undone == Some("payment")).then_some(copy.nth)
        }),
    ];
    let recordings: [&'static [u16]; 3] = [&[502], &[200, 502], &[502, 200, 502]];
    for (name, count) in cases {
        for recorded in recordings {
            for phase in 0..2 {
                for times in 2..=5 {
                    let report = flaky(recorded, times, move |copy, request| {
                        let size = recorded.len();
                        if count(copy, request, size).is_none_or(|count| count % 2 == phase) {
                            recorded[request]
                        } else {
                            recorded[request].min(200)
                        }
                    });
                    let case = format!("{name}, {recorded:?}, phase {phase}, {times} times");
                    assert_eq!(report.causes(), [""; 0], "{case}\n{report}");
                    assert!(
                        report.results.iter().all(|one| one.verdict != Confirmed),
                        "{case}\n{report}"
                    );
                    if name == "undone" || name == "payment" {
                        assert!(report.unstable(), "{case}\n{report}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_single_replay_can_be_fooled_by_a_failure_that_comes_and_goes() {
    // This is why one replay is not the default. Undoing payment seems to
    // fix the failure, but only every second time.
    let status = |copy: Started, _| {
        if copy.undone == Some("payment") && copy.nth.is_multiple_of(2) {
            200
        } else {
            502
        }
    };
    assert_eq!(flaky(&[502], 1, status).causes(), ["payment"]);
    assert_eq!(flaky(&[502], 2, status).causes(), [""; 0]);
}

#[test]
fn the_report_says_how_many_replays_each_result_is_based_on() {
    for times in [1, 2, 5] {
        let report = flaky(&[502], times, |copy, _| {
            if copy.undone == Some("payment") {
                200
            } else {
                502
            }
        });
        assert_eq!(report.baseline, times);
        assert!(report.results.iter().all(|one| one.replays == times));
        assert_eq!(report.causes(), ["payment"]);
        let count = if times == 1 {
            "1 replay".to_owned()
        } else {
            format!("{times} replays")
        };
        assert_eq!(
            report.to_string(),
            format!(
                "\
1 of 1 recorded requests failed.
With nothing undone, the same requests fail again ({count}).
  shop: ruled out, undoing it fixes 0 of 1 failed requests ({count})
  stock: ruled out, undoing it fixes 0 of 1 failed requests ({count})
  payment: confirmed by replay, undoing it fixes 1 of 1 failed requests ({count})
The cause is payment."
            )
        );
    }
}

/// Starts a service that answers `/0` with 200 after 1.5 seconds, and every
/// other request with 502 at once.
fn slow(_: &[&&str]) -> io::Result<(SocketAddr, ())> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    thread::spawn(move || {
        unblame_http::serve(&listener, |request| {
            if request.path == "/0" {
                thread::sleep(Duration::from_millis(1500));
                Response::new(200, "late")
            } else {
                Response::new(502, "now")
            }
        })
    });
    Ok((address, ()))
}

#[test]
fn a_slow_reply_needs_a_longer_timeout() {
    let recording = recording(&[200, 502]);
    let short = Duration::from_secs(1);
    let report = judge_with_timeout(&recording, "shop", &CHANGES, 1, short, slow).unwrap();
    assert!(report.timed_out);
    assert_eq!(report.mismatches, 1);

    let long = Duration::from_secs(3);
    let report = judge_with_timeout(&recording, "shop", &CHANGES, 1, long, slow).unwrap();
    assert!(!report.timed_out);
    assert_eq!(report.mismatches, 0);
    assert_eq!(report.baseline, 1);
}

#[test]
fn one_change_is_never_undone_again_as_all_changes_together() {
    let starts = RefCell::new(0);
    let report = judge(&recording(&[502]), "shop", &["payment"], 2, |_| {
        *starts.borrow_mut() += 1;
        Ok((service(&[502])?, ()))
    })
    .unwrap();
    assert_eq!(report.together, None);
    assert_eq!(starts.into_inner(), 4);
    assert!(report.to_string().ends_with(
        "\nNo single change fixes every failed request. \
         Several changes may cause the failure together, or the cause is not listed."
    ));
}

#[test]
fn all_changes_together_are_not_undone_after_an_unstable_result() {
    // Undoing payment fixes the failure only in the first replay.
    let report = flaky(&[502], 3, |copy, _| {
        if copy.undone == Some("payment") && copy.nth == 0 {
            200
        } else {
            502
        }
    });
    assert!(report.results[2].unstable);
    assert_eq!(report.together, None);
    assert!(
        report
            .to_string()
            .ends_with("because the failure is unstable.")
    );
}

#[test]
fn undoing_all_changes_together_can_be_unstable_too() {
    // With all of them undone, the failure is fixed only in the second replay.
    let report = flaky(&[502], 3, |copy, _| {
        if copy.undone == Some("all") && copy.nth == 1 {
            200
        } else {
            502
        }
    });
    let together = report.together.as_ref().unwrap();
    assert_eq!((together.verdict, together.unstable), (CannotTell, true));
    assert_eq!(together.replays, 2);
    assert!(report.unstable());
    let text = report.to_string();
    assert!(
        text.ends_with(
            "\n  all changes together: cannot tell, the replays do not agree, \
             so the failure is unstable (2 replays)\n\
             No cause is named, because the failure is unstable."
        ),
        "{text}"
    );
}

#[test]
fn a_copy_with_all_changes_undone_that_does_not_start_names_no_cause() {
    let report = judge(&recording(&[502]), "shop", &CHANGES, 1, |changes| {
        if changes.len() > 1 {
            Err(io::Error::other("shop v1 does not fit stock v1\nmore"))
        } else {
            Ok((service(&[502])?, ()))
        }
    })
    .unwrap();
    let together = report.together.as_ref().unwrap();
    assert_eq!((together.verdict, together.replays), (CannotTell, 0));
    let text = report.to_string();
    assert!(
        text.ends_with(
            "\n  all changes together: cannot tell, because a copy with them undone \
             did not start: shop v1 does not fit stock v1\n\
             No single change fixes every failed request. \
             Several changes may cause the failure together, or the cause is not listed."
        ),
        "{text}"
    );
}

/// Judges four changes of which `b` and `d` must be undone together, and
/// returns the report and the changes undone in each copy. `start` can
/// replace a copy: given the changes undone, it returns `None` to start the
/// usual one.
fn four(
    start: impl Fn(&[&str], usize) -> Option<io::Result<u16>>,
) -> (Report, Vec<Vec<&'static str>>) {
    const FOUR: [&str; 4] = ["a", "b", "c", "d"];
    let copies = RefCell::new(Vec::<Vec<&'static str>>::new());
    let report = judge(&recording(&[502]), "shop", &FOUR, 1, |changes| {
        let changes: Vec<&'static str> = changes.iter().map(|change| **change).collect();
        let nth = copies
            .borrow()
            .iter()
            .filter(|copy| **copy == changes)
            .count();
        copies.borrow_mut().push(changes.clone());
        let usual = if changes.contains(&"b") && changes.contains(&"d") {
            200
        } else {
            502
        };
        let status = start(&changes, nth).unwrap_or(Ok(usual))?;
        Ok((serve(move |_| status)?, ()))
    })
    .unwrap();
    (report, copies.into_inner())
}

#[test]
fn of_four_changes_the_two_that_are_needed_are_named() {
    let (report, copies) = four(|_, _| None);
    assert_eq!(report.needed, ["b", "d"]);
    assert!(report.found());
    let sets: Vec<_> = report.sets.iter().map(|set| set.changes.clone()).collect();
    assert_eq!(sets, [vec!["b", "c", "d"], vec!["c", "d"], vec!["b", "d"],]);
    // Nothing undone, each change alone, all together, then at most one set
    // for each change.
    assert_eq!(copies.len(), 1 + 4 + 1 + 3);
    assert!(copies.len() <= 1 + 4 + 1 + 4);
    assert!(report.to_string().ends_with(
        "\n  b, c and d together: confirmed by replay, undoing them fixes 1 of 1 failed requests (1 replay)\n\
         \x20 c and d together: ruled out, undoing them fixes 0 of 1 failed requests (1 replay)\n\
         \x20 b and d together: confirmed by replay, undoing them fixes 1 of 1 failed requests (1 replay)\n\
         The cause is b and d together: undoing both fixes every failed request."
    ));
}

#[test]
fn the_search_stops_when_the_replays_of_a_set_do_not_agree() {
    // With 2 replays, the first set fixes the failure only the first time.
    const THREE: [&str; 3] = ["a", "b", "c"];
    let copies = RefCell::new(Vec::<Vec<&'static str>>::new());
    let report = judge(&recording(&[502]), "shop", &THREE, 2, |changes| {
        let changes: Vec<&'static str> = changes.iter().map(|change| **change).collect();
        let nth = copies
            .borrow()
            .iter()
            .filter(|copy| **copy == changes)
            .count();
        copies.borrow_mut().push(changes.clone());
        let status = match changes.len() {
            3 => 200,
            2 if nth == 0 => 200,
            _ => 502,
        };
        Ok((serve(move |_| status)?, ()))
    })
    .unwrap();
    assert_eq!(report.sets.len(), 1);
    assert!(report.sets[0].tested.unstable);
    assert_eq!(report.needed, [""; 0]);
    assert!(!report.found());
    assert!(report.unstable());
    assert!(report.to_string().ends_with(
        "\n  b and c together: cannot tell, the replays do not agree, so the failure is unstable (2 replays)\n\
         No cause is named, because the failure is unstable."
    ));
}

#[test]
fn a_change_whose_set_does_not_start_is_kept() {
    // Without a, the copy does not start, so a stays in the set.
    let (report, _) = four(|changes, _| {
        (changes.len() > 1 && changes.len() < 4 && !changes.contains(&"a"))
            .then(|| Err(io::Error::other("b v1 needs a v1")))
    });
    assert_eq!(report.sets[0].changes, ["b", "c", "d"]);
    assert_eq!(report.sets[0].tested.verdict, CannotTell);
    assert_eq!(
        report.sets[0].tested.not_started.as_deref(),
        Some("b v1 needs a v1")
    );
    assert_eq!(report.needed, ["a", "b", "d"]);
    assert!(report.to_string().contains(
        "\n  b, c and d together: cannot tell, because a copy with them undone did not start: b v1 needs a v1\n"
    ));
}
