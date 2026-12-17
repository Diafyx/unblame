//! Finds which change caused a failure, by replaying the recorded traffic with
//! one change undone at a time.
//!
//! The first replay has nothing undone, and every request must get the same
//! status as in the recording. If one does not, the copy does not behave like
//! the real services did, so nothing it shows about a change can be trusted.
//! Every result is then [`Verdict::CannotTell`].
//!
//! After that there is one replay for each change, with only that change
//! undone:
//!
//! | With the change undone | Verdict |
//! |---|---|
//! | At least one failed request works | [`Verdict::Confirmed`] |
//! | Every failed request fails as before, and nothing else goes wrong | [`Verdict::RuledOut`] |
//! | No failed request works, but something goes wrong in a new way | [`Verdict::CannotTell`] |
//!
//! A request works if its status is below 400. It fails if its status is 500
//! or more, or if there is no reply. A failed request that is now refused, with
//! a status such as `404`, is not counted as fixed, because it may never have
//! reached the part that fails.
//!
//! What the result can and cannot tell:
//!
//! - Each replay runs once. A failure that comes and goes can give a wrong
//!   result.
//! - If two changes each cause the failure on their own, undoing one of them
//!   fixes nothing. Both are ruled out, and the report says that no single
//!   change fixes every failed request.
//! - The limits of [`unblame_replay`] are limits here too.
//!
//! # Example
//!
//! ```
//! use std::net::TcpListener;
//! use unblame_http::{Request, Response};
//! use unblame_judge::{Verdict, judge};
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
//! // Starts a copy of the services. This one fails unless payment is undone.
//! let start = |undone: Option<&&str>| {
//!     let status = if undone == Some(&"payment") { 200 } else { 502 };
//!     let copy = TcpListener::bind("127.0.0.1:0")?;
//!     let address = copy.local_addr()?;
//!     std::thread::spawn(move || {
//!         unblame_http::serve(&copy, move |_| Response::new(status, ""))
//!     });
//!     Ok((address, ()))
//! };
//!
//! let report = judge(&recording, "shop", &["stock", "payment"], start)?;
//! assert_eq!(report.results[0].verdict, Verdict::RuledOut);
//! assert_eq!(report.results[1].verdict, Verdict::Confirmed);
//! assert!(report.to_string().ends_with("The cause is payment."));
//! # Ok::<(), std::io::Error>(())
//! ```

use std::fmt;
use std::io;
use std::net::SocketAddr;
use unblame_record::Exchange;
use unblame_replay::{Answer, Reply, failed};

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
    /// How many failed requests work with the change undone.
    pub fixed: usize,
    /// How many requests go wrong in a way they did not in the recording.
    pub new_problems: usize,
}

/// The result of [`judge`]. Its text form is made for people to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// How many requests from customers the recording has.
    pub requests: usize,
    /// How many of them failed in the recording.
    pub failures: usize,
    /// How many requests got another status than in the recording when nothing
    /// was undone. If this is not 0, no change was tested.
    pub mismatches: usize,
    /// One result for each change, in the order the changes were given.
    pub results: Vec<Tested>,
}

impl Report {
    /// The changes that fix every failed request when undone. With more than
    /// one, undoing any one of them is enough.
    #[must_use]
    pub fn causes(&self) -> Vec<&str> {
        self.results
            .iter()
            .filter(|tested| tested.fixed == self.failures)
            .map(|tested| tested.change.as_str())
            .collect()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            requests,
            failures,
            mismatches,
            results,
        } = self;
        writeln!(f, "{failures} of {requests} recorded requests failed.")?;

        if *mismatches > 0 {
            writeln!(
                f,
                "With nothing undone, {mismatches} of {requests} requests do not get the recorded status."
            )?;
            for tested in results {
                writeln!(f, "  {}: {}", tested.change, tested.verdict)?;
            }
            return f.write_str(
                "A change can be tested only if the first replay matches the recording.",
            );
        }

        writeln!(f, "With nothing undone, the same requests fail again.")?;
        for tested in results {
            let Tested {
                change,
                verdict,
                fixed,
                new_problems,
            } = tested;
            write!(
                f,
                "  {change}: {verdict}, undoing it fixes {fixed} of {failures} failed requests"
            )?;
            if *new_problems > 0 {
                write!(
                    f,
                    ", but {new_problems} of {requests} requests go wrong in a new way"
                )?;
            }
            writeln!(f)?;
        }
        match self.causes()[..] {
            [] => f.write_str(
                "No single change fixes every failed request. \
                 Several changes may cause the failure together, or the cause is not listed.",
            ),
            [cause] => write!(f, "The cause is {cause}."),
            ref causes => write!(
                f,
                "Undoing any one of these fixes every failed request: {}.",
                causes.join(", ")
            ),
        }
    }
}

/// Replays the requests to `service` once with nothing undone, then once for
/// each change with only that change undone.
///
/// `start` starts a fresh copy of the services, with one change undone or with
/// none. It returns the address customers call, and a value that keeps the copy
/// running. That value is dropped after the replay, before the next copy
/// starts.
///
/// If the first replay does not match the recording, there are no more
/// replays.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidInput`], and starts
/// nothing, if there are no changes, or if the recording has no failed request
/// to `service`. Also returns the first error from `start` or from
/// [`unblame_replay::replay`].
pub fn judge<C: fmt::Display, Running>(
    recording: &[Exchange],
    service: &str,
    changes: &[C],
    mut start: impl FnMut(Option<&C>) -> io::Result<(SocketAddr, Running)>,
) -> io::Result<Report> {
    let replies: Vec<_> = recording
        .iter()
        .filter(|exchange| exchange.service == service)
        .map(|exchange| &exchange.reply)
        .collect();
    let failures = replies.iter().filter(|reply| failed(reply)).count();
    if failures == 0 {
        return Err(invalid(format!(
            "the recording has no failed request to {service}"
        )));
    }
    if changes.is_empty() {
        return Err(invalid("there are no changes to test".to_owned()));
    }

    let mut replay = |undone| {
        let (address, _running) = start(undone)?;
        unblame_replay::replay(recording, service, address)
    };
    let first = replay(None)?;
    let mismatches = first.iter().filter(|answer| !same_status(answer)).count();

    let mut results = Vec::new();
    for change in changes {
        let (verdict, fixed, new_problems) = if mismatches > 0 {
            (Verdict::CannotTell, 0, 0)
        } else {
            weigh(&replay(Some(change))?)
        };
        results.push(Tested {
            change: change.to_string(),
            verdict,
            fixed,
            new_problems,
        });
    }
    Ok(Report {
        requests: replies.len(),
        failures,
        mismatches,
        results,
    })
}

/// Decides what one replay says about the change that was undone in it. Also
/// returns the number of fixed requests and of new problems.
fn weigh(answers: &[Answer]) -> (Verdict, usize, usize) {
    let fixed = answers
        .iter()
        .filter(|answer| failed(&answer.recorded) && works(&answer.replayed))
        .count();
    let new_problems = answers
        .iter()
        .filter(|answer| !works(&answer.replayed) && !same_status(answer))
        .count();
    let verdict = match (fixed, new_problems) {
        (0, 0) => Verdict::RuledOut,
        (0, _) => Verdict::CannotTell,
        _ => Verdict::Confirmed,
    };
    (verdict, fixed, new_problems)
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
