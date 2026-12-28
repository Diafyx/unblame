//! Sends the requests in a recording to a fresh copy of the services, and
//! puts every new reply next to the recorded one.
//!
//! Only the requests from customers are sent again. The services in the copy
//! make all the other calls themselves, to each other:
//!
//! ```text
//! recording -> replay -> shop -> stock
//!                             -> payment
//! ```
//!
//! What a replay can and cannot tell:
//!
//! - The copy must start in the same state as the recorded services did. If
//!   the shop had 20 laptops when the recording began, the copy needs 20 too.
//! - Requests are sent one after another, each after the reply to the one
//!   before. A failure that needs two requests at the same time, or a lot of
//!   load, may not show up.
//! - [`replay`] itself connects to one address, which must be on this machine.
//!   Whoever starts the copy must make sure that its services call only each
//!   other.
//!
//! # Example
//!
//! ```
//! use std::net::TcpListener;
//! use unblame_http::{Request, Response};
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
//! let copy = TcpListener::bind("127.0.0.1:0")?;
//! let address = copy.local_addr()?;
//! std::thread::spawn(move || {
//!     unblame_http::serve(&copy, |_| Response::new(200, "order placed"))
//! });
//!
//! let answers = unblame_replay::replay(&recording, "shop", address)?;
//! assert!(answers[0].differs());
//! assert!(unblame_replay::failed(&answers[0].recorded));
//! assert!(!unblame_replay::failed(&answers[0].replayed));
//! # Ok::<(), std::io::Error>(())
//! ```

use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use unblame_http::{Hold, Request, Response};
use unblame_record::Exchange;

/// The reply to a request, or why there was none.
pub type Reply = Result<Response, String>;

/// One recorded request, with the reply it got then and the reply it got now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The request, as it was recorded and sent again.
    pub request: Request,
    /// The reply in the recording.
    pub recorded: Reply,
    /// The reply from the copy.
    pub replayed: Reply,
}

impl Answer {
    /// Whether the two replies differ in status, headers or body.
    ///
    /// The `date` header is ignored, because it changes on every run. So are
    /// the order of the headers and the case of their names, which mean
    /// nothing in HTTP. Two missing replies are the same, whatever the reason,
    /// because the caller gets nothing both times.
    #[must_use]
    pub fn differs(&self) -> bool {
        match (&self.recorded, &self.replayed) {
            (Ok(recorded), Ok(replayed)) => {
                recorded.status != replayed.status
                    || recorded.body != replayed.body
                    || comparable_headers(recorded) != comparable_headers(replayed)
            }
            (Err(_), Err(_)) => false,
            _ => true,
        }
    }
}

/// Whether a reply means that the service failed: a status of 500 or more, or
/// no reply at all. A refusal such as `404` or `409` is an answer, not a
/// failure.
#[must_use]
pub fn failed(reply: &Reply) -> bool {
    reply.as_ref().map_or(true, |reply| reply.status >= 500)
}

/// Sends every recorded request to `service` again, to `address`, one after
/// another in the order they first arrived. Returns one answer for each.
///
/// `service` must be the one that customers call, and that no other service
/// calls. The copy makes the calls between services itself, so sending those
/// too would make them happen twice.
///
/// Requests are sent exactly as they were recorded. This includes the `host`
/// header, which can hold an old address, but nothing connects to it.
///
/// A request that gets no reply is an answer too, and does not stop the
/// replay.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidInput`], and sends
/// nothing, if `address` is not on this machine, because a replay must never
/// reach a real system, or if the recording has no request to `service`,
/// because then there is nothing to compare.
pub fn replay(
    recording: &[Exchange],
    service: &str,
    address: SocketAddr,
) -> io::Result<Vec<Answer>> {
    replay_with_timeout(recording, service, address, unblame_http::TIMEOUT)
}

/// Like [`replay`], but each read or write may wait for `timeout` instead of
/// [`unblame_http::TIMEOUT`]. A request that gets no reply in time has a
/// reason that says so, made by [`unblame_record::reason`].
///
/// # Errors
///
/// The same as for [`replay`].
pub fn replay_with_timeout(
    recording: &[Exchange],
    service: &str,
    address: SocketAddr,
    timeout: Duration,
) -> io::Result<Vec<Answer>> {
    if !address.ip().is_loopback() {
        return Err(invalid(format!("{address} is not on this machine")));
    }
    let mut exchanges: Vec<_> = recording
        .iter()
        .filter(|exchange| exchange.service == service)
        .collect();
    if exchanges.is_empty() {
        return Err(invalid(format!(
            "the recording has no request to {service}"
        )));
    }
    exchanges.sort_by_key(|exchange| exchange.start);

    let answers = exchanges.into_iter().map(|exchange| Answer {
        request: exchange.request.clone(),
        recorded: exchange.reply.clone(),
        replayed: unblame_http::send_with(
            address,
            &exchange.request,
            timeout,
            &mut Hold::default(),
        )
        .map_err(|error| unblame_record::reason(&error)),
    });
    Ok(answers.collect())
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// The headers in a form that can be compared. See [`Answer::differs`].
fn comparable_headers(response: &Response) -> Vec<(String, &str)> {
    let mut headers: Vec<_> = response
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.as_str()))
        .filter(|(name, _)| name != "date")
        .collect();
    // By name only. The order of two headers with one name does matter, and
    // this sort keeps it.
    headers.sort_by(|(one, _), (other, _)| one.cmp(other));
    headers
}
