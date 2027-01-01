//! Finds which change caused a failure, by replaying the recorded traffic with
//! one change undone at a time.
//!
//! Every replay runs several times, each time against a fresh copy, because a
//! failure that comes and goes can make the wrong change look like the cause.
//! The `times` argument of [`judge`] says how often. [`DEFAULT_TIMES`] is the
//! safe choice.
//!
//! First the traffic is replayed with nothing undone, and every request must
//! get the same status as in the recording, every time. If one does not, the
//! copy does not behave like the real services did, so nothing it shows about
//! a change can be trusted. Every result is then [`Verdict::CannotTell`].
//!
//! After that the traffic is replayed for each change, with only that change
//! undone:
//!
//! | With the change undone | Verdict |
//! |---|---|
//! | The copy does not start | [`Verdict::CannotTell`], and the other changes are still tested |
//! | The replays do not agree | [`Verdict::CannotTell`], and the failure is unstable |
//! | At least one failed request works | [`Verdict::Confirmed`] |
//! | Every failed request fails as before, and nothing else goes wrong | [`Verdict::RuledOut`] |
//! | No failed request works, but something goes wrong in a new way | [`Verdict::CannotTell`] |
//!
//! A request works if its status is below 400. It fails if its status is 500
//! or more, or if there is no reply. A failed request that is now refused, with
//! a status such as `404`, is not counted as fixed, because it may never have
//! reached the part that fails.
//!
//! Two replays agree if every request is fixed in both or in neither, and goes
//! wrong in a new way in both or in neither. The exact status may differ: `200`
//! and `201` both work.
//!
//! If no single change fixes every failed request, the traffic is replayed
//! once more with every change undone together, in [`Report::together`].
//! That tells two cases apart:
//!
//! - Undoing every change fixes every failed request. Then the cause is among
//!   the changes, but more than one of them must be undone. For example, two
//!   changes each break the same requests on their own, so undoing one of
//!   them fixes nothing.
//! - Undoing every change fixes nothing. Then the requests fail with the old
//!   version of every service too, so none of the changes caused the failure.
//!
//! This replay runs only if there is more than one change, every change could
//! be tested, and the failure is stable. When one change fixes every failed
//! request, no more copies start than for the changes one at a time.
//!
//! In the first case, smaller sets of changes are replayed to find the ones
//! that must be undone together, in [`Report::needed`]:
//!
//! 1. If some changes fixed part of the failed requests on their own, those
//!    changes together. When each change breaks other requests, this finds
//!    the answer at once.
//! 2. Then one change at a time is left out. If the rest still fix every
//!    failed request, the change stays out.
//!
//! This is at most one test for each change, so the number of copies is
//! known before judging starts. Every change in the set found is needed, but
//! another, smaller set may work too: the search does not try every set. A
//! set is kept only if every replay with it undone fixes every failed request
//! and nothing new goes wrong. If the replays of a set do not agree, the
//! search stops, and no cause is named.
//!
//! What the result can and cannot tell:
//!
//! - A failure that comes and goes can still give a wrong result if it happens
//!   to behave the same way in every replay. More replays make this less
//!   likely, but each one starts a fresh copy, so judging takes longer.
//! - The limits of [`unblame_replay`] are limits here too.
//!
//! # Example
//!
//! ```
//! use std::net::TcpListener;
//! use unblame_http::{Request, Response};
//! use unblame_judge::{DEFAULT_TIMES, Verdict, judge};
//! use unblame_record::Exchange;
//!
//! // Normally this comes from `unblame_record::load`.
//! let recording = [Exchange {
//!     service: "shop".to_owned(),
//!     start: 0,
//!     end: 1,
//!     request: Request::post("/order", "item=pen"),
//!     reply: Ok(Response::new(502, "order failed")),
//! }];
//!
//! // Starts a copy of the services, with the changes in `undone` undone. This
//! // one fails unless payment is undone.
//! let start = |undone: &[&&str]| {
//!     let status = if undone.contains(&&"payment") { 200 } else { 502 };
//!     let copy = TcpListener::bind("127.0.0.1:0")?;
//!     let address = copy.local_addr()?;
//!     std::thread::spawn(move || {
//!         unblame_http::serve(&copy, move |_| Response::new(status, ""))
//!     });
//!     Ok((address, ()))
//! };
//!
//! let report = judge(&recording, "shop", &["stock", "payment"], DEFAULT_TIMES, start)?;
//! assert_eq!(report.results[0].verdict, Verdict::RuledOut);
//! assert_eq!(report.results[1].verdict, Verdict::Confirmed);
//! assert_eq!(report.results[1].replays, DEFAULT_TIMES);
//! assert!(report.to_string().ends_with("The cause is payment."));
//! # Ok::<(), std::io::Error>(())
//! ```

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use unblame_record::Exchange;
use unblame_replay::{Answer, Reply, failed};

/// How many times [`judge`] replays the traffic with nothing undone, and for
/// each change, unless told otherwise.
///
/// 3 finds a failure that comes and goes every second time, and keeps the
/// number of copies small. A failure that comes back more rarely needs more.
pub const DEFAULT_TIMES: usize = 3;

/// What the replays say about one change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Undoing the change made failed requests work. [`Tested::fixed`] says how
    /// many: it may be only some of them.
    Confirmed,
    /// Undoing only this change made no difference to the failure.
    RuledOut,
    /// The replays do not show whether the change matters.
    CannotTell,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Confirmed => "confirmed by replay",
            Self::RuledOut => "ruled out",
            Self::CannotTell => "cannot tell",
        })
    }
}

/// The result for one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tested {
    /// The name of the change.
    pub change: String,
    /// What the replays say about it.
    pub verdict: Verdict,
    /// How many failed requests work in every replay with the change undone.
    pub fixed: usize,
    /// How many requests go wrong in a way they did not in the recording, in
    /// at least one replay with the change undone.
    pub new_problems: usize,
    /// How many replays with the change undone the result is based on. It is 0
    /// if the change was not tested.
    pub replays: usize,
    /// Whether the replays with the change undone did not agree. The verdict
    /// is then [`Verdict::CannotTell`].
    pub unstable: bool,
    /// Why a copy with the change undone did not start, if it did not. The
    /// verdict is then [`Verdict::CannotTell`].
    pub not_started: Option<String>,
}

/// A set of changes undone together, and what the replays say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// The changes, in the order they were given.
    pub changes: Vec<String>,
    /// What the replays say. Its [`Tested::change`] is the names of the
    /// changes, separated by `, `.
    pub tested: Tested,
}

/// The result of [`judge`]. Its text form is made for people to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// How many requests from customers the recording has.
    pub requests: usize,
    /// How many of them failed in the recording.
    pub failures: usize,
    /// How many replays with nothing undone ran. They stop at the first one
    /// that does not match the recording.
    pub baseline: usize,
    /// How many requests got another status than in the recording, in the
    /// last replay with nothing undone. If this is not 0, no change was
    /// tested.
    pub mismatches: usize,
    /// One result for each change, in the order the changes were given.
    pub results: Vec<Tested>,
    /// The result with every change undone together. Its
    /// [`Tested::change`] names them all. It is `None` if this was not
    /// tested: when one change fixes every failed request, when there is only
    /// one change, or when a result above cannot be trusted.
    pub together: Option<Tested>,
    /// The smaller sets of changes tested after all of them together, in
    /// order, while looking for the changes that must be undone together.
    pub sets: Vec<Set>,
    /// The changes that must be undone together to fix every failed request,
    /// in the order they were given. Empty if no such set was found. Undoing
    /// them together fixed every failed request in every replay, with nothing
    /// new going wrong. Every change in it was needed: leaving it out, from
    /// this set or a larger one, did not fix every failed request.
    pub needed: Vec<String>,
    /// Whether a request in any replay got no reply because a service took
    /// too long. More time may then change the result.
    pub timed_out: bool,
}

impl Report {
    /// The changes that fix every failed request when undone. With more than
    /// one, undoing any one of them is enough.
    #[must_use]
    pub fn causes(&self) -> Vec<&str> {
        self.results
            .iter()
            .filter(|tested| tested.verdict == Verdict::Confirmed && tested.fixed == self.failures)
            .map(|tested| tested.change.as_str())
            .collect()
    }

    /// What the report concludes. Its last line says the same in words.
    #[must_use]
    pub fn conclusion(&self) -> Conclusion {
        if self.mismatches > 0 {
            return Conclusion::Mismatch;
        }
        match self.causes()[..] {
            [_] => Conclusion::Cause,
            [_, _, ..] => Conclusion::AnyOf,
            [] if self.unstable() => Conclusion::Unstable,
            [] if self
                .results
                .iter()
                .any(|tested| tested.not_started.is_some()) =>
            {
                Conclusion::Untested
            }
            [] if !self.needed.is_empty() => Conclusion::Together,
            [] if self
                .together
                .as_ref()
                .is_some_and(|together| together.verdict == Verdict::RuledOut) =>
            {
                Conclusion::NotListed
            }
            [] => Conclusion::Unknown,
        }
    }

    /// Whether a cause was named: one change, any one of several changes, or
    /// a set of changes that must be undone together.
    #[must_use]
    pub fn found(&self) -> bool {
        matches!(
            self.conclusion(),
            Conclusion::Cause | Conclusion::AnyOf | Conclusion::Together
        )
    }

    /// Whether the replays showed a failure that comes and goes: with nothing
    /// undone, with one of the changes undone, or with several of them.
    #[must_use]
    pub fn unstable(&self) -> bool {
        (self.mismatches > 0 && self.baseline > 1)
            || self
                .results
                .iter()
                .chain(&self.together)
                .chain(self.sets.iter().map(|set| &set.tested))
                .any(|tested| tested.unstable)
    }
}

/// What a [`Report`] concludes, from [`Report::conclusion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conclusion {
    /// Undoing one change fixes every failed request: the one in
    /// [`Report::causes`].
    Cause,
    /// Undoing any one of several changes fixes every failed request: those
    /// in [`Report::causes`].
    AnyOf,
    /// The changes in [`Report::needed`] must be undone together.
    Together,
    /// The replays with nothing undone do not match the recording, so no
    /// change was tested.
    Mismatch,
    /// The replays do not agree with each other, so no cause is named.
    Unstable,
    /// A change could not be tested, because its copy did not start. It may
    /// be the cause.
    Untested,
    /// Undoing every change together fixes none of the failed requests, so
    /// none of the changes caused them.
    NotListed,
    /// No change, and no set of changes, was found to fix every failed
    /// request.
    Unknown,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            requests,
            failures,
            baseline,
            mismatches,
            results,
            together,
            sets,
            needed: _,
            timed_out: _,
        } = self;
        writeln!(f, "{failures} of {requests} recorded requests failed.")?;

        if *mismatches > 0 {
            write!(
                f,
                "With nothing undone, {mismatches} of {requests} requests do not get the recorded status"
            )?;
            if *baseline > 1 {
                writeln!(
                    f,
                    " in replay {baseline}. An earlier replay matched, so the failure is unstable."
                )?;
            } else {
                writeln!(f, ".")?;
            }
            for tested in results {
                writeln!(f, "  {}: {}", tested.change, tested.verdict)?;
            }
        } else {
            writeln!(
                f,
                "With nothing undone, the same requests fail again ({}).",
                Replays(*baseline)
            )?;
            for tested in results {
                Line {
                    tested,
                    name: &tested.change,
                    them: false,
                    failures: *failures,
                    requests: *requests,
                }
                .fmt(f)?;
            }
            if let Some(tested) = together {
                Line {
                    tested,
                    name: "all changes together",
                    them: true,
                    failures: *failures,
                    requests: *requests,
                }
                .fmt(f)?;
            }
            for Set { changes, tested } in sets {
                Line {
                    tested,
                    name: &format!("{} together", list(changes)),
                    them: true,
                    failures: *failures,
                    requests: *requests,
                }
                .fmt(f)?;
            }
        }
        self.last_line(f)
    }
}

impl Report {
    /// The last line of the text form: the conclusion in words.
    fn last_line(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let needed = &self.needed;
        match self.conclusion() {
            Conclusion::Cause => write!(f, "The cause is {}.", self.causes().concat()),
            Conclusion::AnyOf => write!(
                f,
                "Undoing any one of these fixes every failed request: {}.",
                self.causes().join(", ")
            ),
            Conclusion::Together => write!(
                f,
                "The cause is {} together: undoing {} fixes every failed request.",
                list(needed),
                if needed.len() == 2 {
                    "both"
                } else {
                    "all of them"
                }
            ),
            Conclusion::Mismatch => f.write_str(
                "A change can be tested only if every replay with nothing undone matches \
             the recording.",
            ),
            Conclusion::Unstable => {
                f.write_str("No cause is named, because the failure is unstable.")
            }
            Conclusion::Untested => f.write_str(
                "No change that could be tested fixes every failed request. \
             The cause may be a change that could not be tested.",
            ),
            Conclusion::NotListed => f.write_str(
                "Undoing all the changes together fixes none of the failed requests either, \
             so none of the listed changes caused them. The cause is not in the list, \
             such as a change of data or of a service without an `old` command.",
            ),
            Conclusion::Unknown => f.write_str(
                "No single change fixes every failed request. \
             Several changes may cause the failure together, or the cause is not listed.",
            ),
        }
    }
}

/// One line of the report: what the replays say about one change, or about
/// all of them together.
struct Line<'a> {
    tested: &'a Tested,
    name: &'a str,
    /// Whether the line is about more than one change, so it says "them".
    them: bool,
    failures: usize,
    requests: usize,
}

impl fmt::Display for Line<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Tested {
            verdict,
            fixed,
            new_problems,
            replays,
            unstable,
            not_started,
            change: _,
        } = self.tested;
        let (name, failures, requests) = (self.name, self.failures, self.requests);
        let it = if self.them { "them" } else { "it" };
        write!(f, "  {name}: {verdict}, ")?;
        if let Some(why) = not_started {
            let why = why.lines().next().unwrap_or_default();
            return writeln!(f, "because a copy with {it} undone did not start: {why}");
        }
        if *unstable {
            f.write_str("the replays do not agree, so the failure is unstable")?;
        } else {
            write!(
                f,
                "undoing {it} fixes {fixed} of {failures} failed requests"
            )?;
            if *new_problems > 0 {
                write!(
                    f,
                    ", but {new_problems} of {requests} requests go wrong in a new way"
                )?;
            }
        }
        writeln!(f, " ({})", Replays(*replays))
    }
}

/// Names as a list for people: `a`, `a and b`, `a, b and c`.
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Whether the replays say that undoing a change, or a set of changes, fixes
/// every failed request in every replay, with nothing new going wrong.
fn fixes_all(tested: &Tested, failures: usize) -> bool {
    tested.verdict == Verdict::Confirmed && tested.fixed == failures && tested.new_problems == 0
}

/// A number of replays, as text.
struct Replays(usize);

impl fmt::Display for Replays {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            1 => f.write_str("1 replay"),
            times => write!(f, "{times} replays"),
        }
    }
}

/// Replays the requests to `service` `times` times with nothing undone, then
/// `times` times for each change with only that change undone. If no single
/// change fixes every failed request, it replays `times` times more with
/// every change undone together, and then with smaller sets of changes. The
/// module docs say when.
///
/// `start` starts a fresh copy of the services, with the changes it gets
/// undone. With none, nothing is undone. It returns the address customers
/// call, and a value that keeps the copy running. That value is dropped after
/// the replay, before the next copy starts.
///
/// There are fewer replays when more cannot change the result. If a replay
/// with nothing undone does not match the recording, there are no more
/// replays. If two replays of a change do not agree, that change is not
/// replayed again.
///
/// If `start` fails with a change undone, that change is
/// [`Verdict::CannotTell`], [`Tested::not_started`] keeps the error, and the
/// other changes are still tested.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidInput`], and starts
/// nothing, if `times` is 0, if there are no changes, or if the recording has
/// no failed request to `service`. Also returns the first error from `start`
/// with nothing undone, or from [`unblame_replay::replay`].
pub fn judge<C: fmt::Display, Running>(
    recording: &[Exchange],
    service: &str,
    changes: &[C],
    times: usize,
    start: impl FnMut(&[&C]) -> io::Result<(SocketAddr, Running)>,
) -> io::Result<Report> {
    judge_with_timeout(
        recording,
        service,
        changes,
        times,
        unblame_http::TIMEOUT,
        start,
    )
}

/// Like [`judge`], but each read or write in the replays may wait for
/// `timeout` instead of [`unblame_http::TIMEOUT`].
///
/// # Errors
///
/// The same as for [`judge`].
pub fn judge_with_timeout<C: fmt::Display, Running>(
    recording: &[Exchange],
    service: &str,
    changes: &[C],
    times: usize,
    timeout: Duration,
    mut start: impl FnMut(&[&C]) -> io::Result<(SocketAddr, Running)>,
) -> io::Result<Report> {
    let replies: Vec<_> = recording
        .iter()
        .filter(|exchange| exchange.service == service)
        .map(|exchange| &exchange.reply)
        .collect();
    let failures = replies.iter().filter(|reply| failed(reply)).count();
    if times == 0 {
        return Err(invalid(
            "the number of replays must be at least 1".to_owned(),
        ));
    }
    if failures == 0 {
        return Err(invalid(format!(
            "the recording has no failed request to {service}"
        )));
    }
    if changes.is_empty() {
        return Err(invalid("there are no changes to test".to_owned()));
    }

    let mut timed_out = false;
    // The copy keeps running until the replay is done.
    let mut replay = |(address, _running): (SocketAddr, Running)| {
        let answers = unblame_replay::replay_with_timeout(recording, service, address, timeout)?;
        timed_out |= answers
            .iter()
            .any(|answer| unblame_record::timed_out(&answer.replayed));
        Ok::<_, io::Error>(answers)
    };
    let mut baseline = 0;
    let mut mismatches = 0;
    while baseline < times && mismatches == 0 {
        let answers = replay(start(&[])?)?;
        baseline += 1;
        mismatches = answers.iter().filter(|answer| !same_status(answer)).count();
    }

    // Replays with the changes in `undone` undone, and weighs the result.
    let mut test = |name: String, undone: &[&C]| {
        let mut runs = Vec::new();
        let mut not_started = None;
        // Stops early when the replays so far do not agree.
        while mismatches == 0 && runs.len() < times && runs.iter().all(|run| *run == runs[0]) {
            match start(undone) {
                Ok(copy) => runs.push(outcomes(&replay(copy)?)),
                Err(error) => {
                    not_started = Some(error.to_string());
                    break;
                }
            }
        }
        Ok::<_, io::Error>(weigh(name, &runs, not_started))
    };
    let mut results = Vec::new();
    for change in changes {
        results.push(test(change.to_string(), &[change])?);
    }
    let stuck = mismatches == 0
        && changes.len() > 1
        && results
            .iter()
            .all(|tested| !tested.unstable && tested.not_started.is_none())
        && !results
            .iter()
            .any(|tested| tested.verdict == Verdict::Confirmed && tested.fixed == failures);
    // Replays with the changes at these places in `changes` undone together.
    let mut test_set = |places: &[usize]| {
        let undone: Vec<&C> = places.iter().map(|&place| &changes[place]).collect();
        let names: Vec<String> = undone.iter().map(ToString::to_string).collect();
        let tested = test(names.join(", "), &undone)?;
        Ok::<_, io::Error>(Set {
            changes: names,
            tested,
        })
    };
    let all: Vec<usize> = (0..changes.len()).collect();
    let together = if stuck {
        Some(test_set(&all)?.tested)
    } else {
        None
    };

    let (sets, needed) = if together
        .as_ref()
        .is_some_and(|together| fixes_all(together, failures))
    {
        search(&results, failures, test_set)?
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(Report {
        requests: replies.len(),
        failures,
        baseline,
        mismatches,
        results,
        together,
        sets,
        needed,
        timed_out,
    })
}

/// Looks for the changes that must be undone together, after undoing all of
/// them fixed every failed request and no single one did. `results` has the
/// result of each change alone. `test_set` replays with the changes at the
/// given places undone together. Returns the sets tested, and the names of
/// the changes needed, or none if a set was unstable.
///
/// Every set that is kept fixes every failed request, so the last one kept
/// is confirmed by replay.
fn search(
    results: &[Tested],
    failures: usize,
    mut test_set: impl FnMut(&[usize]) -> io::Result<Set>,
) -> io::Result<(Vec<Set>, Vec<String>)> {
    let mut sets = Vec::new();
    let mut kept: Vec<usize> = (0..results.len()).collect();
    let mut stable = true;
    // First the changes that fixed some failed requests on their own,
    // together. If each one breaks other requests, that is the answer.
    let some: Vec<usize> = (0..results.len())
        .filter(|&place| results[place].verdict == Verdict::Confirmed)
        .collect();
    if some.len() > 1 && some.len() < results.len() {
        let set = test_set(&some)?;
        stable = !set.tested.unstable;
        if fixes_all(&set.tested, failures) {
            kept = some;
        }
        sets.push(set);
    }
    // Then leave out one change at a time, and keep it out if the rest still
    // fix every failed request. A set of one was tested already, and none of
    // them fixes every failed request.
    let mut place = 0;
    while stable && place < kept.len() {
        if kept.len() > 2 {
            let mut rest = kept.clone();
            rest.remove(place);
            let set = test_set(&rest)?;
            stable = !set.tested.unstable;
            let fixed = fixes_all(&set.tested, failures);
            sets.push(set);
            if fixed {
                kept = rest;
                continue;
            }
        }
        place += 1;
    }
    let needed = if stable {
        kept.iter()
            .map(|&place| results[place].change.clone())
            .collect()
    } else {
        Vec::new()
    };
    Ok((sets, needed))
}

/// What one replay with a change undone shows about one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    /// It failed in the recording, and works now.
    fixed: bool,
    /// It does not work, and its status is not the one in the recording.
    new_problem: bool,
}

fn outcomes(answers: &[Answer]) -> Vec<Outcome> {
    answers
        .iter()
        .map(|answer| Outcome {
            fixed: failed(&answer.recorded) && works(&answer.replayed),
            new_problem: !works(&answer.replayed) && !same_status(answer),
        })
        .collect()
}

/// Decides what the replays of one change say. `runs` has the outcomes of each
/// replay, and is empty if the change was not tested. `not_started` is why a
/// copy with the change undone did not start.
fn weigh(change: String, runs: &[Vec<Outcome>], not_started: Option<String>) -> Tested {
    let requests = runs.first().map_or(0, Vec::len);
    let fixed = (0..requests)
        .filter(|&request| runs.iter().all(|run| run[request].fixed))
        .count();
    let new_problems = (0..requests)
        .filter(|&request| runs.iter().any(|run| run[request].new_problem))
        .count();
    let unstable = runs.iter().any(|run| *run != runs[0]);
    let untested = runs.is_empty() || not_started.is_some();
    let verdict = match (untested || unstable, fixed, new_problems) {
        (true, ..) | (false, 0, 1..) => Verdict::CannotTell,
        (false, 0, 0) => Verdict::RuledOut,
        (false, ..) => Verdict::Confirmed,
    };
    Tested {
        change,
        verdict,
        fixed,
        new_problems,
        replays: runs.len(),
        unstable,
        not_started,
    }
}

/// Whether the customer got what they asked for.
fn works(reply: &Reply) -> bool {
    reply.as_ref().is_ok_and(|reply| reply.status < 400)
}

/// Whether both replies have the same status, or both are missing.
fn same_status(answer: &Answer) -> bool {
    let status = |reply: &Reply| reply.as_ref().ok().map(|reply| reply.status);
    status(&answer.recorded) == status(&answer.replayed)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
