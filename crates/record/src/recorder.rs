//! Passes traffic through and writes it to a file.

use crate::{Exchange, format};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;
use unblame_http::{Budget, Hold, Request, Response, Settings};

/// The most memory, in bytes, that the messages under way through one
/// [`Recorder`] may take together: 1 GiB.
pub const MAX_MEMORY: usize = 1024 * 1024 * 1024;

/// The start of the body of a `502 Bad Gateway` from a recorder. The reason
/// follows it.
const BAD_GATEWAY: &str = "unblame could not pass on a reply from the service: ";

/// Records the traffic of one or more services to one file.
///
/// Passing the traffic on always comes first. If the file cannot be written,
/// for example because the disk is full, the services keep working, nothing
/// more is recorded, and [`Recorder::finish`] returns the error.
///
/// The messages under way to and from all the watched services share
/// [`MAX_MEMORY`]. A request that would go over it gets `503 Service
/// Unavailable`, with a reason that names the limit. It never reaches the
/// service, so it is not recorded. A reply that would go over it is not
/// passed on: the caller gets `502 Bad Gateway` with the reason, and the
/// reason is recorded.
pub struct Recorder {
    log: Arc<Log>,
    /// How long one read or write may wait, on both sides of the recorder.
    timeout: Duration,
    /// The memory that all the watched services share.
    budget: Budget,
}

impl Recorder {
    /// Starts a new recording. On Unix, only the current user can read the
    /// file, because recorded traffic can hold private data.
    ///
    /// # Errors
    ///
    /// Returns an error if the file already exists, so a recording is never
    /// overwritten by mistake, or if it cannot be created.
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        file.write_all(&format::file_header())?;
        Ok(Self::new(file, MAX_MEMORY))
    }

    /// Sets how long one read or one write may wait, both for a caller and for
    /// the service, in the services watched from now on. The default is
    /// [`unblame_http::TIMEOUT`].
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A recorder whose messages under way take at most `memory` bytes.
    fn new(file: File, memory: usize) -> Self {
        Self {
            timeout: unblame_http::TIMEOUT,
            budget: Budget::new(memory),
            log: Arc::new(Log {
                clock: AtomicU64::new(0),
                output: Mutex::new(Output {
                    file: Some(file),
                    count: 0,
                    error: None,
                }),
            }),
        }
    }

    /// Starts recording one service. Returns a new local address: callers use
    /// it instead of `address`, and every request is passed on to `address`.
    ///
    /// A caller gets the service's own reply. If the service gives none, or
    /// one that cannot be passed on, such as one over the size limit, the
    /// caller gets `502 Bad Gateway`. Its body is "unblame could not pass on a
    /// reply from the service: " and the reason, and the reason is recorded.
    /// [`crate::reason`] makes it.
    ///
    /// A caller may send many requests on one connection, one after another.
    /// Each one is passed on over a new connection to the service, and is
    /// recorded as an exchange of its own, in the order they came.
    ///
    /// The new address works until the program ends, even after
    /// [`Recorder::finish`].
    ///
    /// # Errors
    ///
    /// Returns an error if the system gives no address or no thread.
    pub fn watch(&self, service: &str, address: SocketAddr) -> io::Result<SocketAddr> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let new_address = listener.local_addr()?;
        let log = Arc::clone(&self.log);
        let service = service.to_owned();
        let timeout = self.timeout;
        let settings = Settings::new()
            .with_timeout(timeout)
            .with_budget(&self.budget);
        thread::Builder::new()
            .name(format!("record-{service}"))
            .spawn(move || {
                let handler_log = Arc::clone(&log);
                let result =
                    unblame_http::serve_with(&listener, &settings, move |request, hold| {
                        handler_log.pass_on(&service, address, request, timeout, hold)
                    });
                if let Err(error) = result {
                    log.output().fail(error);
                }
            })?;
        Ok(new_address)
    }

    /// How many requests and replies did not fit in [`MAX_MEMORY`] so far.
    #[must_use]
    pub fn refused(&self) -> u64 {
        self.budget.refused()
    }

    /// Ends the recording and returns how many exchanges it holds. An exchange
    /// that has no reply yet is not in the file.
    ///
    /// A recording that is never finished reads as cut off.
    ///
    /// # Errors
    ///
    /// Returns the first error from writing the file or from a watched
    /// address. The exchanges before it are in the file.
    pub fn finish(self) -> io::Result<u64> {
        let mut output = self.log.output();
        if let Some(error) = output.error.take() {
            return Err(error);
        }
        if let Some(mut file) = output.file.take() {
            file.write_all(&format::end_record(output.count)?)?;
            file.sync_all()?;
        }
        Ok(output.count)
    }
}

/// What all the watched services share.
struct Log {
    /// Counts requests and replies, to keep their order.
    clock: AtomicU64,
    output: Mutex<Output>,
}

struct Output {
    /// `None` once the recording is finished or has failed.
    file: Option<File>,
    /// How many exchanges are in the file.
    count: u64,
    /// Why the recording failed.
    error: Option<io::Error>,
}

impl Log {
    /// Sends a request to the service, records the exchange and returns the
    /// reply. Writing comes before returning, so once a caller has its reply,
    /// the exchange is in the file.
    ///
    /// The reply is counted in `hold`, the hold of the caller's connection.
    fn pass_on(
        &self,
        service: &str,
        address: SocketAddr,
        request: Request,
        timeout: Duration,
        hold: &mut Hold,
    ) -> Response {
        let start = self.tick();
        let reply = unblame_http::send_with(address, &request, timeout, hold)
            .map_err(|error| crate::reason(&error));
        let exchange = Exchange {
            service: service.to_owned(),
            start,
            end: self.tick(),
            request,
            reply,
        };
        // Made while the file is locked, so that only one record at a time is
        // in memory beside the messages it copies.
        let mut output = self.output();
        output.write(format::exchange_record(&exchange));
        drop(output);
        // The service may have answered, with a reply that cannot be passed
        // on, such as one that is too large. So the body does not say that it
        // gave none.
        exchange
            .reply
            .unwrap_or_else(|reason| Response::new(502, format!("{BAD_GATEWAY}{reason}")))
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::SeqCst)
    }

    fn output(&self) -> MutexGuard<'_, Output> {
        self.output.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Output {
    fn write(&mut self, record: io::Result<Vec<u8>>) {
        let Some(file) = &mut self.file else {
            return;
        };
        // There is no buffer in between, so if this program is killed, the
        // records it has written stay in the file.
        match record.and_then(|record| file.write_all(&record)) {
            Ok(()) => self.count += 1,
            Err(error) => self.fail(error),
        }
    }

    /// Stops recording. The last record may be half written, so nothing can
    /// follow it.
    fn fail(&mut self, error: io::Error) {
        if self.file.take().is_some() {
            self.error = Some(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// On Linux, every write to `/dev/full` fails as if the disk were full.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_full_disk_does_not_stop_the_traffic() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || unblame_http::serve(&listener, |_| Response::new(200, "fine")));

        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let recorder = Recorder::new(full, MAX_MEMORY);
        let address = recorder.watch("stock", address).unwrap();
        for _ in 0..2 {
            let reply = unblame_http::send(address, &Request::new("GET", "/")).unwrap();
            assert_eq!(reply, Response::new(200, "fine"));
        }
        let error = recorder.finish().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    }

    /// Starts a service on a free local port.
    fn start<H>(handler: H) -> SocketAddr
    where
        H: Fn(Request) -> Response + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || unblame_http::serve(&listener, handler));
        address
    }

    #[test]
    fn the_watched_services_share_one_limit_on_memory() {
        const KIB: usize = 1024;
        let name = format!("unblame-recorder-memory-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        file.write_all(&format::file_header()).unwrap();
        let recorder = Recorder::new(file, 1024 * KIB);
        let send = |address, request: &Request| unblame_http::send(address, request).unwrap();

        // `slow` says when a request has come, and answers when it is told to.
        let (came, has_come) = mpsc::channel();
        let (go, told) = mpsc::channel::<()>();
        let told = Mutex::new(told);
        let slow = start(move |request| {
            came.send(()).unwrap();
            told.lock().unwrap().recv().unwrap();
            Response::new(200, request.body.len().to_string())
        });
        let slow = recorder.watch("slow", slow).unwrap();
        let large = start(|_| Response::new(200, vec![0; 600 * KIB]));
        let large = recorder.watch("large", large).unwrap();
        let echo = recorder
            .watch("echo", start(|request| Response::new(200, request.body)))
            .unwrap();

        // The first request holds 600 KiB until `slow` answers.
        let first = Request::post("/first", vec![1; 600 * KIB]);
        let first = thread::spawn(move || send(slow, &first));
        has_come.recv().unwrap();

        // Another 600 KiB does not fit, whichever service it goes to.
        let reply = send(echo, &Request::post("/refused", vec![2; 600 * KIB]));
        let reason = "the messages under way would need more than 1 MiB of memory";
        assert_eq!((reply.status, reply.body_text()), (503, Some(reason)));
        let reply = send(large, &Request::new("GET", "/large"));
        assert_eq!(reply.status, 502);
        // large did answer, so the body must not say that it did not.
        assert_eq!(
            reply.body_text(),
            Some(
                "unblame could not pass on a reply from the service: \
                 the messages under way would need more than 1 MiB of memory"
            )
        );
        // Below the limit, nothing changes.
        let reply = send(echo, &Request::post("/small", "small"));
        assert_eq!(reply, Response::new(200, "small"));

        go.send(()).unwrap();
        let reply = first.join().unwrap();
        assert_eq!(reply, Response::new(200, (600 * KIB).to_string()));

        // Once the memory is free again, a large request passes as before.
        for _ in 0..100 {
            if recorder.budget.held() == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(recorder.budget.held(), 0);
        go.send(()).unwrap();
        let reply = send(slow, &Request::post("/after", vec![3; 600 * KIB]));
        assert_eq!(reply, Response::new(200, (600 * KIB).to_string()));

        assert_eq!(recorder.refused(), 2);
        assert_eq!(recorder.finish().unwrap(), 4);
        let exchanges = crate::load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        // In the order they came. The refused request never reached a
        // service, so it is not here.
        let paths: Vec<_> = exchanges.iter().map(|e| e.request.path.as_str()).collect();
        assert_eq!(paths, ["/first", "/large", "/small", "/after"]);
        assert_eq!(exchanges[0].request.body, vec![1; 600 * KIB]);
        assert_eq!(exchanges[1].reply, Err(reason.to_owned()));
    }
}
