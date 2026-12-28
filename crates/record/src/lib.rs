//! Records the traffic between services to a file, and reads it back.
//!
//! The recorder sits between a caller and a service. It passes every request
//! on, passes the reply back, and writes both to a file. The service does not
//! change; only the address that callers use does:
//!
//! ```text
//! caller -> recorder -> service
//!               |
//!               v
//!        recording file
//! ```
//!
//! [`Recorder`] writes a recording and [`load`] reads one. The file format is
//! described in `FORMAT.md`.
//!
//! A recording holds every header and body as it was sent, with any passwords
//! and personal data in them. Nothing is hidden yet, so do not record real
//! traffic.
//!
//! # Example
//!
//! ```
//! use std::net::TcpListener;
//! use unblame_http::{Request, Response};
//! use unblame_record::Recorder;
//!
//! let service = TcpListener::bind("127.0.0.1:0")?;
//! let address = service.local_addr()?;
//! std::thread::spawn(move || {
//!     unblame_http::serve(&service, |_| Response::new(200, "left=5"))
//! });
//!
//! # let name = format!("unblame-record-example-{}", std::process::id());
//! # let path = std::env::temp_dir().join(name);
//! let recorder = Recorder::create(&path)?;
//! let address = recorder.watch("stock", address)?;
//! unblame_http::send(address, &Request::new("GET", "/count"))?;
//! recorder.finish()?;
//!
//! let exchanges = unblame_record::load(&path)?;
//! assert_eq!(exchanges[0].service, "stock");
//! assert_eq!(exchanges[0].request.path, "/count");
//! # std::fs::remove_file(&path)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod checksum;
mod format;
mod recorder;

pub use format::{LoadError, Problem, VERSION, load};
pub use recorder::{MAX_MEMORY, Recorder};

use std::io;
use unblame_http::{Request, Response};

/// One request to a service, and what came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    /// The name of the service that was called.
    pub service: String,
    /// When the request arrived. This is not a clock time. The recorder keeps
    /// one count for all the services it watches, and adds one for every
    /// request that arrives and every reply that comes back. So a call made
    /// while another one was open has its `start` and `end` between the other
    /// one's.
    pub start: u64,
    /// When the reply came back, in the same count as `start`.
    pub end: u64,
    /// The request, as the service got it.
    pub request: Request,
    /// The reply, or why there was none, such as a refused connection.
    pub reply: Result<Response, String>,
}

/// How a reason that says the service took too long starts.
const TIMED_OUT: &str = "timed out: ";

/// The text kept for a reply that did not come, as in [`Exchange::reply`].
/// When the service took too long, the text also names `timeout`, the setting
/// that gives services more time.
#[must_use]
pub fn reason(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::TimedOut {
        format!("{TIMED_OUT}{error}. A slow service needs a higher `timeout`.")
    } else {
        error.to_string()
    }
}

/// Whether a reply did not come because the service took too long. See
/// [`reason`].
#[must_use]
pub fn timed_out(reply: &Result<Response, String>) -> bool {
    matches!(reply, Err(reason) if reason.starts_with(TIMED_OUT))
}
