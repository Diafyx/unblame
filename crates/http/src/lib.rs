//! A small HTTP/1.1 library, written with only the Rust standard library.
//!
//! The services, the recorder and the replayer all speak HTTP. HTTP is text
//! sent over a network connection. A request looks like this:
//!
//! ```text
//! POST /order HTTP/1.1
//! host: 127.0.0.1:8080
//! content-length: 19
//!
//! item=pen&quantity=2
//! ```
//!
//! The library has three parts:
//!
//! - Reading and writing messages: [`read_request`], [`write_request`],
//!   [`read_response`] and [`write_response`].
//! - A server that answers each connection on its own thread: [`serve`].
//! - A client that sends one request and waits for the reply: [`send`].
//!
//! Both wait at most [`TIMEOUT`] for each read or write.
//! [`serve_with_timeout`] and [`send_with_timeout`] take another time.
//!
//! Every connection carries one request and one response, and then closes.
//! There is no TLS and no keep-alive.
//!
//! Chunked bodies can be read but are never written. A sender uses them when
//! it does not know the size of a body in advance: it sends pieces, each with
//! its own size. The reader puts the pieces together, so a message that is
//! passed on has the same body with a `content-length`. Header lines after the
//! last piece, called trailers, are dropped.
//!
//! Input from the network is never trusted. Lines, headers and bodies have
//! size limits, reads and writes time out, and malformed input is an error of
//! kind [`io::ErrorKind::InvalidData`], never a panic. A message that ends too
//! early is an error of kind [`io::ErrorKind::UnexpectedEof`].
//!
//! # Example
//!
//! ```
//! use std::net::TcpListener;
//! use unblame_http::{Request, Response};
//!
//! let listener = TcpListener::bind("127.0.0.1:0")?;
//! let address = listener.local_addr()?;
//! std::thread::spawn(move || {
//!     unblame_http::serve(&listener, |request| {
//!         Response::new(200, format!("you asked for {}", request.path))
//!     })
//! });
//!
//! let response = unblame_http::send(address, &Request::new("GET", "/stock"))?;
//! assert_eq!(response.status, 200);
//! assert_eq!(response.body_text(), Some("you asked for /stock"));
//! # Ok::<(), std::io::Error>(())
//! ```

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

/// The longest line, with its line ending, in bytes.
pub const MAX_LINE: usize = 8 * 1024;

/// The most header lines in one message.
pub const MAX_HEADERS: usize = 100;

/// The largest body, in bytes: 16 MiB. A message is held in memory in full,
/// so a connection can need this much for the request and again for the
/// reply.
pub const MAX_BODY: usize = 16 * 1024 * 1024;

/// How long one read or one write on a connection may wait, unless another
/// time is given.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The most connections that [`serve`] answers at the same time. A connection
/// over the limit gets `503 Service Unavailable` and is closed.
pub const MAX_CONNECTIONS: usize = 256;

/// The most interim responses, such as `100 Continue`, before the real one.
const MAX_INTERIM: usize = 100;

/// The room set aside for a body before its bytes arrive.
const FIRST_READ: usize = 64 * 1024;

/// Header names and values, in order.
type Headers = Vec<(String, String)>;

/// An HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method, such as `GET` or `POST`.
    pub method: String,
    /// The target, such as `/order?id=7`.
    pub path: String,
    /// The headers, in order, with names as they were sent. Those that belong
    /// to one connection are never here, because this library writes its own:
    /// `content-length`, `transfer-encoding` and `connection`.
    pub headers: Vec<(String, String)>,
    /// The body. Empty when there is none.
    pub body: Vec<u8>,
}

/// An HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code, such as 200 or 404.
    pub status: u16,
    /// The headers, in order, with names as they were sent, without the ones
    /// that [`Request::headers`] leaves out.
    ///
    /// A response that never has a body keeps its `content-length`. The reply
    /// to a `HEAD` request uses it to say how large the body would be.
    pub headers: Vec<(String, String)>,
    /// The body. Empty when there is none.
    pub body: Vec<u8>,
}

impl Request {
    /// A request with no headers and no body.
    #[must_use]
    pub fn new(method: &str, path: &str) -> Self {
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// A `POST` request with a body.
    #[must_use]
    pub fn post(path: &str, body: impl Into<Vec<u8>>) -> Self {
        Self::new("POST", path).with_body(body)
    }

    /// Adds a header at the end.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Replaces the body.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// The value of the first header with this name, ignoring case.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The body as text, or `None` if it is not valid UTF-8.
    #[must_use]
    pub fn body_text(&self) -> Option<&str> {
        std::str::from_utf8(&self.body).ok()
    }
}

impl Response {
    /// A response with no headers.
    #[must_use]
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    /// Adds a header at the end.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// The value of the first header with this name, ignoring case.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The body as text, or `None` if it is not valid UTF-8.
    #[must_use]
    pub fn body_text(&self) -> Option<&str> {
        std::str::from_utf8(&self.body).ok()
    }
}

/// Answers requests until accepting a connection fails. Each connection gets
/// its own thread, up to [`MAX_CONNECTIONS`] at a time.
///
/// A request that cannot be read gets `400 Bad Request` with the reason in
/// the body. If the handler panics, or returns a response that cannot be
/// written, the caller gets `500 Internal Server Error`.
///
/// # Errors
///
/// Returns the error when accepting a connection fails for a reason other
/// than the caller giving up, such as the process running out of files.
pub fn serve<H>(listener: &TcpListener, handler: H) -> io::Result<()>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    serve_with_timeout(listener, TIMEOUT, handler)
}

/// Like [`serve`], but each read or write on a connection may wait for
/// `timeout` instead of [`TIMEOUT`].
///
/// # Errors
///
/// The same as for [`serve`].
pub fn serve_with_timeout<H>(
    listener: &TcpListener,
    timeout: Duration,
    handler: H,
) -> io::Result<()>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    serve_up_to(listener, handler, MAX_CONNECTIONS, timeout)
}

fn serve_up_to<H>(
    listener: &TcpListener,
    handler: H,
    limit: usize,
    timeout: Duration,
) -> io::Result<()>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    // Arc lets many threads share one handler and one counter.
    let handler = Arc::new(handler);
    let open = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) if caller_gave_up(&error) => continue,
            Err(error) => return Err(error),
        };
        // Taken before the check, so two connections cannot both see room
        // for one. Given back when the slot is dropped, even after a panic.
        let slot = Slot::take(&open);
        if slot.count > limit {
            // An error only means this caller is gone.
            let _ = refuse(stream, timeout);
            continue;
        }
        let handler = Arc::clone(&handler);
        // If the thread cannot start, the closure is dropped with the slot
        // and the stream, so only this connection is lost.
        let _ = thread::Builder::new()
            .name("http-connection".to_owned())
            .spawn(move || {
                let _slot = slot;
                // An error only means this caller is gone.
                let _ = answer(stream, &*handler, timeout);
            });
    }
    Ok(())
}

/// One of the connections that [`serve`] counts.
struct Slot {
    open: Arc<AtomicUsize>,
    /// The number of open connections, this one included.
    count: usize,
}

impl Slot {
    fn take(open: &Arc<AtomicUsize>) -> Self {
        let count = open.fetch_add(1, Ordering::SeqCst) + 1;
        Self {
            open: Arc::clone(open),
            count,
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Errors from accepting a connection that only affect that connection.
fn caller_gave_up(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    )
}

fn refuse(mut stream: TcpStream, timeout: Duration) -> io::Result<()> {
    set_timeouts(&stream, timeout)?;
    // The request is not read, so its method is not known.
    let response = Response::new(503, "too many connections");
    write_response(&mut stream, &response, "GET")
}

fn answer(
    mut stream: TcpStream,
    handler: &(dyn Fn(Request) -> Response + Sync),
    timeout: Duration,
) -> io::Result<()> {
    set_timeouts(&stream, timeout)?;
    let (method, response) = match read_request(&mut BufReader::new(&stream)) {
        Ok(request) => (
            request.method.clone(),
            panic::catch_unwind(AssertUnwindSafe(|| handler(request)))
                .unwrap_or_else(|_| Response::new(500, "the server failed to answer")),
        ),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            ("GET".to_owned(), Response::new(400, error.to_string()))
        }
        Err(error) => return Err(error),
    };
    // A response is checked in full before any of it is written, so a bad
    // one can still be replaced.
    match write_response(&mut stream, &response, &method) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => write_response(
            &mut stream,
            &Response::new(500, "the server made a response that cannot be sent"),
            &method,
        ),
        result => result,
    }
}

/// Sends one request and waits for the reply. Adds a `host` header with the
/// address if the request has none.
///
/// # Errors
///
/// Returns an error if the connection fails, if the request cannot be
/// written (see [`write_request`]), or if the reply cannot be read (see
/// [`read_response`]). If the server takes longer than [`TIMEOUT`] for one
/// step, the error is of kind [`io::ErrorKind::TimedOut`], and says which
/// step and how long it waited.
pub fn send(address: SocketAddr, request: &Request) -> io::Result<Response> {
    send_with_timeout(address, request, TIMEOUT)
}

/// Like [`send`], but each step may wait for `timeout` instead of
/// [`TIMEOUT`].
///
/// # Errors
///
/// The same as for [`send`].
pub fn send_with_timeout(
    address: SocketAddr,
    request: &Request,
    timeout: Duration,
) -> io::Result<Response> {
    let waited = |error, what| late(error, what, timeout);
    let mut stream = TcpStream::connect_timeout(&address, timeout)
        .map_err(|error| waited(error, "did not accept the connection within"))?;
    set_timeouts(&stream, timeout)?;
    let written = if request.header("host").is_some() {
        write_request(&mut stream, request)
    } else {
        let request = request.clone().with_header("host", &address.to_string());
        write_request(&mut stream, &request)
    };
    written.map_err(|error| waited(error, "took in no data for"))?;
    read_response(&mut BufReader::new(&stream), &request.method)
        .map_err(|error| waited(error, "sent nothing for"))
}

fn set_timeouts(stream: &TcpStream, timeout: Duration) -> io::Result<()> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))
}

/// Turns the error of a read or write that waited too long into one of kind
/// [`io::ErrorKind::TimedOut`] that says what the server did not do. Other
/// errors stay as they are.
fn late(error: io::Error, what: &str, timeout: Duration) -> io::Error {
    // A read or write past its timeout fails with `WouldBlock` on Unix and
    // with `TimedOut` on Windows.
    if !matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        return error;
    }
    let time = match timeout.as_secs() {
        1 if timeout.subsec_nanos() == 0 => "1 second".to_owned(),
        seconds if timeout.subsec_nanos() == 0 => format!("{seconds} seconds"),
        _ => format!("{timeout:?}"),
    };
    io::Error::new(io::ErrorKind::TimedOut, format!("the server {what} {time}"))
}

/// Reads one request. A request that is not chunked and has no
/// `content-length` has no body.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidData`] if the request is
/// malformed or over a limit, [`io::ErrorKind::UnexpectedEof`] if it ends too
/// early, and any error from the reader.
pub fn read_request(reader: &mut impl BufRead) -> io::Result<Request> {
    let line = read_line(reader)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("the request line is not `METHOD PATH HTTP/1.1`"));
    };
    if !is_token(method) || !is_target(path) || !is_version(version) {
        return Err(bad("the request line is not `METHOD PATH HTTP/1.1`"));
    }
    let mut headers = read_headers(reader)?;
    let body = match framing(&headers, version)? {
        Framing::Length(length) => read_body(reader, length)?,
        Framing::Chunked => read_chunks(reader)?,
        Framing::Unstated => Vec::new(),
    };
    headers.retain(|(name, _)| !(is_for_connection(name) || is_length(name)));
    Ok(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body,
    })
}

/// Reads the response to a request with this method. The method matters: the
/// reply to `HEAD` states the size of a body, but the body does not follow.
/// Responses with status 204 or 304 never have a body either.
///
/// A response that is not chunked and has no `content-length` has a body that
/// ends when the connection closes. Interim responses, such as `100 Continue`,
/// are skipped.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidData`] if the response is
/// malformed or over a limit, if it switches to another protocol, such as
/// `WebSocket`, or if its body is a stream of server-sent events, which has
/// no end. The error comes before any of that body is read. Returns
/// [`io::ErrorKind::UnexpectedEof`] if it ends too early, and any error from
/// the reader.
pub fn read_response(reader: &mut impl BufRead, method: &str) -> io::Result<Response> {
    for _ in 0..=MAX_INTERIM {
        let response = read_any_response(reader, method)?;
        match response.status {
            101 => return Err(bad("the server switched to another protocol")),
            100..200 => {}
            _ => return Ok(response),
        }
    }
    Err(bad("there are more than 100 interim responses"))
}

/// Reads one response, which may be an interim one.
fn read_any_response(reader: &mut impl BufRead, method: &str) -> io::Result<Response> {
    let line = read_line(reader)?;
    // The reason phrase after the code may hold spaces, or be missing.
    let mut parts = line.splitn(3, ' ');
    let (Some(version), Some(code)) = (parts.next(), parts.next()) else {
        return Err(bad("the status line is not `HTTP/1.1 CODE REASON`"));
    };
    let status = parse_status(code).filter(|_| is_version(version));
    let Some(status) = status else {
        return Err(bad("the status line is not `HTTP/1.1 CODE REASON`"));
    };
    let mut headers = read_headers(reader)?;
    let framing = framing(&headers, version)?;
    let has_body = has_body(method, status);
    if has_body && is_event_stream(&headers) {
        return Err(bad(
            "the reply is a stream of events (`text/event-stream`), and streams are not supported",
        ));
    }
    let body = match framing {
        _ if !has_body => Vec::new(),
        Framing::Length(length) => read_body(reader, length)?,
        Framing::Chunked => read_chunks(reader)?,
        Framing::Unstated => read_to_close(reader)?,
    };
    headers.retain(|(name, _)| !(is_for_connection(name) || has_body && is_length(name)));
    Ok(Response {
        status,
        headers,
        body,
    })
}

/// Writes one request, with `content-length` and `connection: close`.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidData`], and writes
/// nothing, if the request cannot be sent as it is: a method that is not a
/// single word, a path with spaces or control characters, a bad header (see
/// [`write_response`]) or a body over [`MAX_BODY`]. Also returns any error
/// from the writer.
pub fn write_request(writer: &mut impl Write, request: &Request) -> io::Result<()> {
    if !is_token(&request.method) {
        return Err(bad("the method must be one word, such as GET"));
    }
    if !is_target(&request.path) {
        return Err(bad(
            "the path must not be empty or hold spaces or control characters",
        ));
    }
    let first = format!("{} {} HTTP/1.1", request.method, request.path);
    let length = request.body.len().to_string();
    write_message(
        writer,
        &first,
        &request.headers,
        Some(&length),
        &request.body,
    )
}

/// Writes the response to a request with this method, with `content-length`
/// and `connection: close`.
///
/// The reply to `HEAD`, and a response with status 204 or 304, is written
/// without its body. It gets a `content-length` only if the response has that
/// header, or if it is a reply to `HEAD` with a body to take the size from.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidData`], and writes
/// nothing, if the response cannot be sent as it is: a status outside 100 to
/// 999, a header name that is not a single word, a header value with control
/// characters (such as a line break) or spaces at either end, a
/// `transfer-encoding` header, a `content-length` that is used and is not a
/// number, or a body over [`MAX_BODY`]. Also returns any error from the writer.
pub fn write_response(
    writer: &mut impl Write,
    response: &Response,
    method: &str,
) -> io::Result<()> {
    if !(100..=999).contains(&response.status) {
        return Err(bad("the status must be from 100 to 999"));
    }
    let first = format!("HTTP/1.1 {} {}", response.status, reason(response.status));
    let size = response.body.len().to_string();
    if has_body(method, response.status) {
        return write_message(
            writer,
            &first,
            &response.headers,
            Some(&size),
            &response.body,
        );
    }
    let length = match response.header("content-length") {
        Some(stated) => {
            parse_length(stated)?;
            Some(stated)
        }
        None if method == "HEAD" && !response.body.is_empty() => Some(&*size),
        None => None,
    };
    write_message(writer, &first, &response.headers, length, &[])
}

/// Whether the response to this method with this status has a body.
fn has_body(method: &str, status: u16) -> bool {
    method != "HEAD" && status >= 200 && status != 204 && status != 304
}

/// How a message says where its body ends.
enum Framing {
    /// With a `content-length`.
    Length(usize),
    /// With a size before each piece, and a piece of size 0 at the end.
    Chunked,
    /// Not at all.
    Unstated,
}

/// Finds out where the body ends. Anything that two programs could read in two
/// ways is refused, because then one could be tricked into seeing a message
/// that the other does not see.
fn framing(headers: &Headers, version: &str) -> io::Result<Framing> {
    let mut length = None;
    let mut encoding = None;
    for (name, value) in headers {
        if is_length(name) {
            if length.replace(parse_length(value)?).is_some() {
                return Err(bad("there is more than one content-length"));
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && encoding.replace(value).is_some()
        {
            return Err(bad("there is more than one transfer-encoding"));
        }
    }
    match (encoding, length) {
        (None, None) => Ok(Framing::Unstated),
        (None, Some(length)) => Ok(Framing::Length(length)),
        (Some(_), Some(_)) => Err(bad(
            "there is both a transfer-encoding and a content-length",
        )),
        // HTTP/1.0 has no chunked bodies, so nobody can say what this means.
        (Some(_), None) if version == "HTTP/1.0" => {
            Err(bad("an HTTP/1.0 message has a transfer-encoding"))
        }
        (Some(encoding), None) if encoding.eq_ignore_ascii_case("chunked") => Ok(Framing::Chunked),
        (Some(_), None) => Err(bad("the only supported transfer-encoding is chunked")),
    }
}

/// Headers that describe one connection, and not the message.
fn is_for_connection(name: &str) -> bool {
    ["connection", "transfer-encoding", "trailer"]
        .iter()
        .any(|header| name.eq_ignore_ascii_case(header))
}

fn is_length(name: &str) -> bool {
    name.eq_ignore_ascii_case("content-length")
}

/// Reads the header lines up to the empty line that ends them.
fn read_headers(reader: &mut impl BufRead) -> io::Result<Headers> {
    let mut headers = Vec::new();
    for _ in 0..=MAX_HEADERS {
        let line = read_line(reader)?;
        if line.is_empty() {
            return Ok(headers);
        }
        // A line that starts with a space continues the one before. HTTP/1.1
        // no longer allows it, and readers that disagree on it can be tricked.
        if line.starts_with([' ', '\t']) {
            return Err(bad("a header line starts with a space"));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| bad("a header line has no `:`"))?;
        // A space before the `:` is refused for the same reason.
        if !is_token(name) {
            return Err(bad("a header name is not a single word"));
        }
        let value = value.trim_matches([' ', '\t']);
        if !is_value(value) {
            return Err(bad("a header value holds a control character"));
        }
        headers.push((name.to_owned(), value.to_owned()));
    }
    Err(bad("there are more than 100 header lines"))
}

/// Parses a `content-length`: digits only. The size may be over [`MAX_BODY`],
/// because a reply to `HEAD` can state the size of a large file.
fn parse_length(value: &str) -> io::Result<usize> {
    // `parse` alone would also take a leading `+`.
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad("content-length is not a number"));
    }
    // Only a number that is too large for `usize` fails here.
    Ok(value.parse().unwrap_or(usize::MAX))
}

/// Parses the size of a chunk: hexadecimal digits only.
fn parse_chunk_size(value: &str) -> io::Result<usize> {
    // `from_str_radix` alone would also take a leading `+`.
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("the size of a chunk is not a hexadecimal number"));
    }
    Ok(usize::from_str_radix(value, 16).unwrap_or(usize::MAX))
}

/// Parses a status code: exactly three digits, from 100.
fn parse_status(code: &str) -> Option<u16> {
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    code.parse().ok().filter(|status| *status >= 100)
}

/// Reads a body of a known size. Memory grows with the bytes that arrive, not
/// with the size that the sender states, so a sender that states 16 MiB and
/// sends nothing holds no more than a small buffer.
fn read_body(reader: &mut impl BufRead, length: usize) -> io::Result<Vec<u8>> {
    if length > MAX_BODY {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while body.len() < length {
        // Twice the room each time, but never more than `length` in all.
        let start = body.len();
        let step = (length - start).min(start.max(FIRST_READ));
        body.reserve_exact(step);
        body.resize(start + step, 0);
        reader.read_exact(&mut body[start..]).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                cut_off()
            } else {
                error
            }
        })?;
    }
    Ok(body)
}

/// Reads a chunked body and puts the pieces together. Each piece is a line
/// with its size, that many bytes, and a line ending:
///
/// ```text
/// 5
/// hello
/// 0
///
/// ```
fn read_chunks(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line = read_line(reader)?;
        // After a `;` there can be extensions. Nothing here uses them.
        let size = line.split(';').next().unwrap_or_default();
        let size = parse_chunk_size(size.trim_end_matches([' ', '\t']))?;
        if size == 0 {
            // The trailers end with an empty line, like headers do.
            read_headers(reader)?;
            return Ok(body);
        }
        if size > MAX_BODY - body.len() {
            return Err(too_large());
        }
        body.append(&mut read_body(reader, size)?);
        // `read_line` also takes a line feed alone, and could then miss that
        // the size is wrong by one.
        if read_body(reader, 2)? != b"\r\n" {
            return Err(bad("a chunk does not end where its size says"));
        }
    }
}

fn read_to_close(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    // One byte over the limit shows that the body is too large.
    reader.take(MAX_BODY as u64 + 1).read_to_end(&mut body)?;
    if body.len() > MAX_BODY {
        return Err(too_large());
    }
    Ok(body)
}

/// Reads one line, without its line ending. The limit stops a caller from
/// filling memory with one endless line.
fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    reader.take(MAX_LINE as u64).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(if line.len() >= MAX_LINE {
            bad("a line is longer than 8 KiB")
        } else {
            cut_off()
        });
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| bad("a line is not valid UTF-8"))
}

fn write_message(
    writer: &mut impl Write,
    first: &str,
    headers: &[(String, String)],
    length: Option<&str>,
    body: &[u8],
) -> io::Result<()> {
    if body.len() > MAX_BODY {
        return Err(too_large());
    }
    let mut head = format!("{first}\r\n");
    for (name, value) in headers {
        // A line break inside a value could sneak in an extra header. Spaces
        // at either end would be lost when the message is read back.
        if !is_token(name) {
            return Err(bad("a header name must be one word"));
        }
        if !is_value(value) || value.trim_matches([' ', '\t']) != value {
            return Err(bad(
                "a header value must not hold control characters or start or end with a space",
            ));
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(bad("transfer-encoding is not supported"));
        }
        // This library writes these two itself, so they match what it sends.
        if is_length(name) || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if let Some(length) = length {
        head.push_str("content-length: ");
        head.push_str(length);
        head.push_str("\r\n");
    }
    head.push_str("connection: close\r\n\r\n");
    // One buffer, so the message leaves in as few network packets as it can.
    let mut message = head.into_bytes();
    message.extend_from_slice(body);
    writer.write_all(&message)?;
    writer.flush()
}

/// A method or a header name: one or more of the characters HTTP allows in a
/// "token". No spaces, no control characters, no `:`.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A path: not empty, and no spaces or control characters.
fn is_target(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A header value: no control characters except the tab.
fn is_value(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() && c != '\t')
}

fn is_version(text: &str) -> bool {
    text == "HTTP/1.1" || text == "HTTP/1.0"
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The reason phrase for a status code. Readers ignore it, so an unknown code
/// gets a generic one.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

/// Whether the body is a stream of server-sent events. Such a body has no end,
/// so it could never be read in full.
fn is_event_stream(headers: &[(String, String)]) -> bool {
    find_header(headers, "content-type").is_some_and(|value| {
        let kind = value.split(';').next().unwrap_or_default();
        kind.trim().eq_ignore_ascii_case("text/event-stream")
    })
}

fn too_large() -> io::Error {
    bad(&format!(
        "the body is larger than {} MiB",
        MAX_BODY / 1024 / 1024
    ))
}

fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn cut_off() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the message ended before it was complete",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &[u8]) -> io::Result<Request> {
        read_request(&mut &text[..])
    }

    fn parse_response(text: &[u8]) -> io::Result<Response> {
        read_response(&mut &text[..], "GET")
    }

    /// Writes the response to a request with this method.
    fn response_wire(response: &Response, method: &str) -> String {
        let mut bytes = Vec::new();
        write_response(&mut bytes, response, method).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    fn wire(request: &Request) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_request(&mut bytes, request).unwrap();
        bytes
    }

    fn sample() -> Request {
        Request::post("/order?id=7", vec![0, 1, 2, 255, b'\r', b'\n'])
            .with_header("Host", "shop.local")
            .with_header("X-Order-Id", "7")
            .with_header("x-note", "two  spaces\tand a tab inside")
    }

    #[test]
    fn a_request_is_the_same_after_writing_and_reading() {
        for sent in [sample(), Request::new("GET", "/"), Request::post("/x", "")] {
            assert_eq!(parse(&wire(&sent)).unwrap(), sent);
        }
    }

    #[test]
    fn a_response_is_the_same_after_writing_and_reading() {
        for sent in [
            Response::new(409, "out of stock").with_header("Retry-After", "5"),
            Response::new(200, vec![0, 255]),
            Response::new(599, ""),
        ] {
            let mut bytes = Vec::new();
            write_response(&mut bytes, &sent, "GET").unwrap();
            assert_eq!(parse_response(&bytes).unwrap(), sent);
        }
    }

    #[test]
    fn the_library_writes_content_length_and_connection_itself() {
        let request = Request::post("/", "abc")
            .with_header("Content-Length", "99")
            .with_header("Connection", "keep-alive");
        let text = String::from_utf8(wire(&request)).unwrap();
        assert_eq!(
            text,
            "POST / HTTP/1.1\r\ncontent-length: 3\r\nconnection: close\r\n\r\nabc"
        );
        assert_eq!(parse(text.as_bytes()).unwrap(), Request::post("/", "abc"));
    }

    #[test]
    fn header_lookup_ignores_case() {
        let request = sample();
        assert_eq!(request.header("x-order-id"), Some("7"));
        assert_eq!(request.header("missing"), None);
        assert_eq!(Request::post("/", vec![255]).body_text(), None);
        assert_eq!(Request::post("/", "hi").body_text(), Some("hi"));
    }

    #[test]
    fn bad_requests_are_refused() {
        let long_line = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_LINE));
        let many_headers = format!("GET / HTTP/1.1\r\n{}\r\n", "a: b\r\n".repeat(101));
        let cases: &[&[u8]] = &[
            b"hello\r\n\r\n",
            b"GET / HTTP/1.1 extra\r\n\r\n",
            b"GET  / HTTP/1.1\r\n\r\n",
            b"GET / HTTP/2.0\r\n\r\n",
            b"GET / http/1.1\r\n\r\n",
            b"G(T / HTTP/1.1\r\n\r\n",
            b"GET /a\rb HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nno colon here\r\n\r\n",
            b"GET / HTTP/1.1\r\nname : value\r\n\r\n",
            b"GET / HTTP/1.1\r\n: no name\r\n\r\n",
            b"GET / HTTP/1.1\r\na: b\r\n folded: line\r\n\r\n",
            b"GET / HTTP/1.1\r\na: b\rc\r\n\r\n",
            b"GET / HTTP/1.1\r\na: b\0c\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length: abc\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length: +1\r\n\r\nx",
            b"GET / HTTP/1.1\r\ncontent-length: -1\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length:\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length: 1\r\ncontent-length: 1\r\n\r\nx",
            b"GET / HTTP/1.1\r\ncontent-length: 16777217\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length: 99999999999999999999999\r\n\r\n",
            b"GET / HTTP/1.1\r\nTransfer-Encoding: identity\r\n\r\n",
            b"GET / HTTP/1.1\r\ntransfer-encoding: gzip, chunked\r\n\r\n0\r\n\r\n",
            b"GET / HTTP/1.1\r\ntransfer-encoding:\r\n\r\n0\r\n\r\n",
            b"GET / HTTP/1.0\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n",
            b"GET / HTTP/1.1\r\ntransfer-encoding: chunked\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n",
            b"GET / HTTP/1.1\r\ntransfer-encoding: chunked\r\ncontent-length: 5\r\n\r\n0\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length: 5\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n",
            b"GET /\xff HTTP/1.1\r\n\r\n",
            long_line.as_bytes(),
            many_headers.as_bytes(),
        ];
        for text in cases {
            let error = parse(text).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidData,
                "{}",
                String::from_utf8_lossy(text)
            );
        }
    }

    #[test]
    fn exactly_100_headers_and_a_16_mib_body_are_allowed() {
        assert_eq!(MAX_BODY, 16 * 1024 * 1024);
        let text = format!(
            "POST / HTTP/1.1\r\n{}content-length: {MAX_BODY}\r\n\r\n{}",
            "a: b\r\n".repeat(99),
            "x".repeat(MAX_BODY)
        );
        let request = parse(text.as_bytes()).unwrap();
        assert_eq!((request.headers.len(), request.body.len()), (99, MAX_BODY));
    }

    /// Memory follows the bytes that arrive, and a body of an odd size gets a
    /// buffer of exactly its size.
    #[test]
    fn a_body_gets_the_room_it_needs_and_no_more() {
        for size in [
            0,
            1,
            FIRST_READ,
            FIRST_READ + 1,
            10 * 1024 * 1024 + 3,
            MAX_BODY,
        ] {
            let text = [
                format!("POST / HTTP/1.1\r\ncontent-length: {size}\r\n\r\n").into_bytes(),
                vec![b'x'; size],
            ]
            .concat();
            let body = parse(&text).unwrap().body;
            assert_eq!((body.len(), body.capacity()), (size, size));
        }
        let stated = format!("POST / HTTP/1.1\r\ncontent-length: {MAX_BODY}\r\n\r\nhello");
        let error = parse(stated.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        let over = format!(
            "POST / HTTP/1.1\r\ncontent-length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        let error = parse(over.as_bytes()).unwrap_err();
        assert_eq!(error.to_string(), "the body is larger than 16 MiB");
    }

    #[test]
    fn a_cut_off_message_is_an_error_at_every_point() {
        let bytes = wire(&sample());
        for end in 0..bytes.len() {
            let error = parse(&bytes[..end]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "cut at {end}");
        }
    }

    /// A chunked request with everything the format allows: small and large
    /// hexadecimal digits, extensions, leading zeros and trailers.
    const CHUNKED: &str = "POST /upload HTTP/1.1\r\nx-a: 1\r\nTrailer: x-sum\r\n\
        Transfer-Encoding: Chunked\r\n\r\n\
        a\r\n0123456789\r\n\
        00B;name=\"value\"\r\nline\r\nbreak\r\n\
        1 \r\n!\r\n\
        000\r\nx-sum: 22\r\nx-b: 2\r\n\r\n";

    #[test]
    fn a_chunked_body_is_put_together_and_passed_on_with_its_length() {
        let request = parse(CHUNKED.as_bytes()).unwrap();
        let expected = Request::post("/upload", "0123456789line\r\nbreak!").with_header("x-a", "1");
        assert_eq!(request, expected);
        let text = String::from_utf8(wire(&request)).unwrap();
        assert_eq!(
            text,
            "POST /upload HTTP/1.1\r\nx-a: 1\r\ncontent-length: 22\r\nconnection: close\r\n\r\n\
             0123456789line\r\nbreak!"
        );

        // The end of the body is known, so what follows is not part of it.
        let response = parse_response(
            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\nmore",
        );
        assert_eq!(response.unwrap(), Response::new(200, "hi"));
        let empty = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n";
        assert_eq!(parse_response(empty).unwrap(), Response::new(200, ""));
    }

    #[test]
    fn a_cut_off_chunked_message_is_an_error_at_every_point() {
        for end in 0..CHUNKED.len() {
            let error = parse(&CHUNKED.as_bytes()[..end]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "cut at {end}");
        }
    }

    #[test]
    fn damaged_chunks_are_refused() {
        let long_line = format!("1;{}\r\nx\r\n0\r\n\r\n", "a".repeat(MAX_LINE));
        let many_trailers = format!("0\r\n{}\r\n", "a: b\r\n".repeat(101));
        for body in [
            "\r\n\r\n",
            "x\r\n\r\n",
            "+1\r\na\r\n0\r\n\r\n",
            "-1\r\na\r\n0\r\n\r\n",
            "0x1\r\na\r\n0\r\n\r\n",
            " 1\r\na\r\n0\r\n\r\n",
            ";a=b\r\n\r\n",
            // The size is too small, then too large.
            "1\r\nab\r\n0\r\n\r\n",
            "3\r\nab\r\n0\r\n\r\n0\r\n\r\n",
            // Other bytes, or a line feed alone, after the chunk.
            "2\r\nab..0\r\n\r\n",
            "2\r\nab\n0\r\n\r\n",
            "0\r\nnot a trailer\r\n\r\n",
            &long_line,
            &many_trailers,
        ] {
            let text = format!("POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n{body}");
            let error = parse(text.as_bytes()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{body:?}");
        }
    }

    #[test]
    fn the_size_limit_counts_all_chunks_together() {
        let read = |sizes: &[usize]| {
            let mut text = b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
            for &size in sizes {
                write!(text, "{size:x}\r\n{}\r\n", "x".repeat(size)).unwrap();
            }
            text.extend_from_slice(b"0\r\n\r\n");
            parse(&text).map(|request| request.body.len())
        };
        let half = MAX_BODY / 2;
        assert_eq!(read(&[half, half]).unwrap(), MAX_BODY);
        for sizes in [&[half, half, 1][..], &[MAX_BODY + 1]] {
            let error = read(sizes).unwrap_err();
            assert_eq!(error.to_string(), "the body is larger than 16 MiB");
        }
        // The size alone is enough. Nothing waits for the bytes, and a number
        // that does not fit in memory does not wrap around.
        for size in ["1000001", "ffffffffffffffff", "10000000000000001"] {
            let text = format!("POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n{size}\r\n");
            let error = parse(text.as_bytes()).unwrap_err();
            assert_eq!(
                error.to_string(),
                "the body is larger than 16 MiB",
                "{size}"
            );
        }
    }

    #[test]
    fn a_reply_to_head_states_a_size_but_has_no_body() {
        let read = |text: &str, method| read_response(&mut text.as_bytes(), method);
        // The size may be far over the limit, because nothing follows.
        let text = "HTTP/1.1 200 OK\r\nContent-Length: 5000000000\r\n\r\n";
        let reply = read(text, "HEAD").unwrap();
        assert_eq!(
            reply,
            Response::new(200, "").with_header("Content-Length", "5000000000")
        );
        assert!(read(text, "GET").is_err());
        // It is passed on as it came, also when there is no size.
        assert_eq!(
            response_wire(&reply, "HEAD"),
            "HTTP/1.1 200 OK\r\ncontent-length: 5000000000\r\nconnection: close\r\n\r\n"
        );
        let text = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
        let reply = read(text, "HEAD").unwrap();
        assert_eq!(reply, Response::new(200, ""));
        assert_eq!(
            response_wire(&reply, "HEAD"),
            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n"
        );
        // Our own services can answer `HEAD` the same way as `GET`.
        assert_eq!(
            response_wire(&Response::new(200, "hello"), "HEAD"),
            "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\n"
        );
        let bad = Response::new(200, "").with_header("content-length", "5, 5");
        assert!(write_response(&mut Vec::new(), &bad, "HEAD").is_err());
    }

    #[test]
    fn a_status_without_a_body_is_written_without_one() {
        for status in [204, 304] {
            let text = response_wire(&Response::new(status, "ignored"), "GET");
            assert!(text.ends_with("\r\nconnection: close\r\n\r\n"), "{text}");
            assert!(!text.contains("content-length"), "{text}");
        }
        let stated = Response::new(304, "").with_header("Content-Length", "7");
        let text = response_wire(&stated, "GET");
        assert!(text.contains("\r\ncontent-length: 7\r\n"), "{text}");
        assert_eq!(parse_response(text.as_bytes()).unwrap().headers.len(), 1);
    }

    #[test]
    fn interim_responses_are_skipped() {
        let interim = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nlink: </a>\r\n\r\n";
        let last = "HTTP/1.1 201 Created\r\ncontent-length: 2\r\n\r\nok";
        let text = format!("{interim}{last}");
        assert_eq!(
            parse_response(text.as_bytes()).unwrap(),
            Response::new(201, "ok")
        );
        // There must be a real one, after at most 100 others.
        let error = parse_response(interim.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        let one = "HTTP/1.1 100 Continue\r\n\r\n";
        let text = format!("{}{last}", one.repeat(100));
        assert!(parse_response(text.as_bytes()).is_ok());
        let text = format!("{}{last}", one.repeat(101));
        let error = parse_response(text.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        // After this one, the connection no longer speaks HTTP.
        let text = "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\n\r\n";
        let error = parse_response(text.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn bad_responses_are_refused() {
        let cases: &[&[u8]] = &[
            b"HTTP/1.1\r\n\r\n",
            b"HTTP/1.1 20 OK\r\n\r\n",
            b"HTTP/1.1 2000 OK\r\n\r\n",
            b"HTTP/1.1 +20 OK\r\n\r\n",
            b"HTTP/1.1 099 Low\r\n\r\n",
            b"HTTP/2 200 OK\r\n\r\n",
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\ncontent-length: 2\r\n\r\nab",
        ];
        for text in cases {
            let error = parse_response(text).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn response_bodies_follow_the_status_and_content_length() {
        let read = |text: &str| parse_response(text.as_bytes()).unwrap();
        // No content-length: the body runs to the end of the connection.
        assert_eq!(read("HTTP/1.1 200 OK\r\n\r\nall of it").body, b"all of it");
        // These codes never have a body.
        assert_eq!(read("HTTP/1.1 204 No Content\r\n\r\nextra").body, b"");
        assert_eq!(read("HTTP/1.1 304 Not Modified\r\n\r\n").body, b"");
        // The reason phrase may hold spaces or be missing.
        assert_eq!(read("HTTP/1.0 404 Not Found At All\r\n\r\n").status, 404);
        assert_eq!(
            read("HTTP/1.1 200\r\ncontent-length: 0\r\n\r\n").status,
            200
        );
        let huge = format!("HTTP/1.1 200 OK\r\n\r\n{}", "x".repeat(MAX_BODY + 1));
        assert_eq!(
            parse_response(huge.as_bytes()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn what_cannot_be_sent_is_refused_before_writing() {
        let requests = [
            Request::post("/", "").with_header("x", "a\r\nevil: 1"),
            Request::post("/", "").with_header("x", "a\nevil: 1"),
            Request::post("/", "").with_header("x\r\nevil", "1"),
            Request::post("/", "").with_header("bad name", "1"),
            Request::post("/", "").with_header("x", " padded"),
            Request::post("/", "").with_header("Transfer-Encoding", "chunked"),
            Request::new("GET", "/a b"),
            Request::new("GET", ""),
            Request::new("GET / HTTP/1.1\r\nx:", "/"),
            Request::post("/", vec![0; MAX_BODY + 1]),
        ];
        for request in requests {
            let mut bytes = Vec::new();
            let error = write_request(&mut bytes, &request).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{request:?}");
            assert!(bytes.is_empty(), "{request:?}");
        }
        for status in [0, 99, 1000] {
            let response = Response::new(status, "");
            let error = write_response(&mut Vec::new(), &response, "GET").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    /// Changes random bytes of good messages and reads the result. Any outcome
    /// is fine except a panic. The seed is fixed, so every run is the same.
    #[test]
    fn random_damage_never_panics() {
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = move || {
            // xorshift64: a tiny, fast pseudo-random generator.
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let request = wire(&sample());
        let mut response = Vec::new();
        write_response(
            &mut response,
            &Response::new(200, "fine").with_header("a", "b"),
            "GET",
        )
        .unwrap();
        let chunked = CHUNKED.as_bytes().to_vec();
        let chunked_response = CHUNKED.replace("POST /upload HTTP/1.1", "HTTP/1.1 200 OK");
        for good in [request, response, chunked, chunked_response.into_bytes()] {
            for _ in 0..5_000 {
                let mut bytes = good.clone();
                for _ in 0..=next() % 4 {
                    let len = u64::try_from(bytes.len()).unwrap();
                    let at = usize::try_from(next() % len).unwrap();
                    bytes[at] = next().to_le_bytes()[0];
                }
                let _ = parse(&bytes);
                let _ = parse_response(&bytes);
            }
        }
    }

    /// Starts a server on a free local port, with a limit on connections.
    fn start<H>(limit: usize, handler: H) -> SocketAddr
    where
        H: Fn(Request) -> Response + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || serve_up_to(&listener, handler, limit, TIMEOUT));
        address
    }

    /// Sends raw bytes and reads the reply.
    fn send_raw(address: SocketAddr, bytes: &[u8]) -> Response {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(bytes).unwrap();
        read_response(&mut BufReader::new(&stream), "GET").unwrap()
    }

    #[test]
    fn the_server_answers_and_the_client_adds_host() {
        let address = start(MAX_CONNECTIONS, |request| {
            let host = request.header("host").unwrap_or("none").to_owned();
            Response::new(200, format!("{} {} {host}", request.method, request.path))
                .with_header("x-seen", "yes")
        });
        let response = send(address, &Request::post("/order", "item=pen")).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.header("x-seen"), Some("yes"));
        assert_eq!(
            response.body_text(),
            Some(format!("POST /order {address}").as_str())
        );
        let named = Request::new("GET", "/").with_header("Host", "shop.local");
        let response = send(address, &named).unwrap();
        assert_eq!(response.body_text(), Some("GET / shop.local"));
    }

    #[test]
    fn the_server_and_the_client_speak_head() {
        let address = start(MAX_CONNECTIONS, |request| match &*request.path {
            "/panic" => panic!("this handler panics on purpose"),
            _ => Response::new(200, "hello"),
        });
        for (path, status, length) in [("/", 200, "5"), ("/panic", 500, "27")] {
            let reply = send(address, &Request::new("HEAD", path)).unwrap();
            assert_eq!(
                reply,
                Response::new(status, "").with_header("content-length", length)
            );
            // Nothing comes after the headers.
            let mut stream = TcpStream::connect(address).unwrap();
            write!(stream, "HEAD {path} HTTP/1.1\r\n\r\n").unwrap();
            let mut text = String::new();
            stream.read_to_string(&mut text).unwrap();
            assert!(text.ends_with("\r\n\r\n"), "{text}");
        }
    }

    #[test]
    fn the_server_answers_bad_requests_with_400() {
        let address = start(MAX_CONNECTIONS, |_| Response::new(200, "never"));
        let response = send_raw(address, b"GET / HTTP/1.1\r\nname : value\r\n\r\n");
        assert_eq!(response.status, 400);
        assert_eq!(
            response.body_text(),
            Some("a header name is not a single word")
        );
    }

    #[test]
    fn the_server_answers_500_when_the_handler_fails() {
        let address = start(MAX_CONNECTIONS, |request| match request.path.as_str() {
            "/panic" => panic!("this handler panics on purpose"),
            _ => Response::new(200, "").with_header("x", "line\r\nbreak"),
        });
        for path in ["/panic", "/bad-header"] {
            let response = send(address, &Request::new("GET", path)).unwrap();
            assert_eq!(response.status, 500, "{path}");
        }
        // The server still answers after a panic.
        let response = send(address, &Request::new("GET", "/panic")).unwrap();
        assert_eq!(response.status, 500);
    }

    #[test]
    fn the_server_refuses_connections_over_the_limit() {
        let address = start(1, |_| Response::new(200, "ok"));
        // This connection sends nothing, so it holds the only slot.
        let held = TcpStream::connect(address).unwrap();
        let mut refused = TcpStream::connect(address).unwrap();
        let response = read_response(&mut BufReader::new(&mut refused), "GET").unwrap();
        assert_eq!(response.status, 503);
        // Once the first connection closes, its slot is free again. Until the
        // server notices, a try gets 503, or a reset connection, because a
        // refused request is never read.
        drop(held);
        let answered = (0..100).any(|_| {
            let ok = send(address, &Request::new("GET", "/")).is_ok_and(|r| r.status == 200);
            if !ok {
                thread::sleep(Duration::from_millis(20));
            }
            ok
        });
        assert!(answered, "the slot was never given back");
    }

    #[test]
    fn a_stream_of_events_is_refused_before_its_body() {
        let stream =
            "HTTP/1.1 200 OK\r\ncontent-type: Text/Event-Stream; charset=utf-8\r\n\r\ndata: 1\n\n";
        let error = parse_response(stream.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error.to_string().contains("streams are not supported"),
            "{error}"
        );
        // Other kinds of body are read as before.
        let page = "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\r\n<p>";
        assert_eq!(parse_response(page.as_bytes()).unwrap().body, b"<p>");

        // A server that starts a stream and never ends it: the error comes at
        // once, not after the timeout.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            thread::sleep(Duration::from_secs(30));
        });
        let started = std::time::Instant::now();
        let request = Request::new("GET", "/events");
        let error = send_with_timeout(address, &request, Duration::from_secs(20)).unwrap_err();
        assert!(
            error.to_string().contains("streams are not supported"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// Starts a server that takes connections and never answers.
    fn silent() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                held.push(stream);
            }
        });
        address
    }

    #[test]
    fn the_client_says_how_long_it_waited() {
        let address = silent();
        let request = Request::new("GET", "/");
        for (timeout, said) in [
            (
                Duration::from_millis(200),
                "the server sent nothing for 200ms",
            ),
            (
                Duration::from_secs(1),
                "the server sent nothing for 1 second",
            ),
        ] {
            let started = std::time::Instant::now();
            let error = send_with_timeout(address, &request, timeout).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert_eq!(error.to_string(), said);
            assert!(started.elapsed() >= timeout);
            assert!(started.elapsed() < timeout + Duration::from_secs(3));
        }
    }

    #[test]
    fn the_client_waits_as_long_as_it_is_told() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            serve(&listener, |_| {
                thread::sleep(Duration::from_millis(600));
                Response::new(200, "late")
            })
        });
        let request = Request::new("GET", "/");
        let error = send_with_timeout(address, &request, Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let reply = send_with_timeout(address, &request, Duration::from_secs(2)).unwrap();
        assert_eq!(reply.body_text(), Some("late"));
    }

    #[test]
    fn the_server_waits_as_long_as_it_is_told() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            serve_with_timeout(&listener, Duration::from_millis(200), |_| {
                Response::new(200, "ok")
            })
        });
        // A caller that sends nothing is dropped after the server's timeout.
        let mut quiet = TcpStream::connect(address).unwrap();
        quiet
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let started = std::time::Instant::now();
        let mut rest = Vec::new();
        quiet.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // A caller that is in time gets its answer.
        let reply = send(address, &Request::new("GET", "/")).unwrap();
        assert_eq!(reply.body_text(), Some("ok"));
    }
}
