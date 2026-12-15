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
//! Every connection carries one request and one response, and then closes.
//! There is no TLS, no keep-alive and no chunked body: a message with a
//! `transfer-encoding` header is refused.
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

/// The largest body, in bytes.
pub const MAX_BODY: usize = 1024 * 1024;

/// How long one read or one write on a connection may wait.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The most connections that [`serve`] answers at the same time. A connection
/// over the limit gets `503 Service Unavailable` and is closed.
pub const MAX_CONNECTIONS: usize = 256;

/// Header names and values, in order.
type Headers = Vec<(String, String)>;

/// An HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method, such as `GET` or `POST`.
    pub method: String,
    /// The target, such as `/order?id=7`.
    pub path: String,
    /// The headers, in order, with names as they were sent. `content-length`
    /// and `connection` are never here: this library writes them itself.
    pub headers: Vec<(String, String)>,
    /// The body. Empty when there is none.
    pub body: Vec<u8>,
}

/// An HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code, such as 200 or 404.
    pub status: u16,
    /// The headers, in order, with names as they were sent. `content-length`
    /// and `connection` are never here: this library writes them itself.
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
    serve_up_to(listener, handler, MAX_CONNECTIONS)
}

fn serve_up_to<H>(listener: &TcpListener, handler: H, limit: usize) -> io::Result<()>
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
            let _ = refuse(stream);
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
                let _ = answer(stream, &*handler);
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

fn refuse(mut stream: TcpStream) -> io::Result<()> {
    set_timeouts(&stream)?;
    write_response(&mut stream, &Response::new(503, "too many connections"))
}

fn answer(mut stream: TcpStream, handler: &(dyn Fn(Request) -> Response + Sync)) -> io::Result<()> {
    set_timeouts(&stream)?;
    let response = match read_request(&mut BufReader::new(&stream)) {
        Ok(request) => panic::catch_unwind(AssertUnwindSafe(|| handler(request)))
            .unwrap_or_else(|_| Response::new(500, "the server failed to answer")),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            Response::new(400, error.to_string())
        }
        Err(error) => return Err(error),
    };
    // A response is checked in full before any of it is written, so a bad
    // one can still be replaced.
    match write_response(&mut stream, &response) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => write_response(
            &mut stream,
            &Response::new(500, "the server made a response that cannot be sent"),
        ),
        result => result,
    }
}

/// Sends one request and waits for the reply. Adds a `host` header with the
/// address if the request has none.
///
/// # Errors
///
/// Returns an error if the connection fails or times out, if the request
/// cannot be written (see [`write_request`]), or if the reply cannot be read
/// (see [`read_response`]).
pub fn send(address: SocketAddr, request: &Request) -> io::Result<Response> {
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    set_timeouts(&stream)?;
    if request.header("host").is_some() {
        write_request(&mut stream, request)?;
    } else {
        let request = request.clone().with_header("host", &address.to_string());
        write_request(&mut stream, &request)?;
    }
    read_response(&mut BufReader::new(&stream))
}

fn set_timeouts(stream: &TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))
}

/// Reads one request. A request without `content-length` has no body.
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
    let (headers, length) = read_headers(reader)?;
    let body = read_body(reader, length.unwrap_or(0))?;
    Ok(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body,
    })
}

/// Reads one response. A response without `content-length` has a body that
/// ends when the connection closes. Responses with status 1xx, 204 or 304
/// never have a body.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidData`] if the response is
/// malformed or over a limit, [`io::ErrorKind::UnexpectedEof`] if it ends too
/// early, and any error from the reader.
pub fn read_response(reader: &mut impl BufRead) -> io::Result<Response> {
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
    let (headers, length) = read_headers(reader)?;
    let body = if status < 200 || status == 204 || status == 304 {
        Vec::new()
    } else if let Some(length) = length {
        read_body(reader, length)?
    } else {
        read_to_close(reader)?
    };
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
    write_message(writer, &first, &request.headers, &request.body)
}

/// Writes one response, with `content-length` and `connection: close`.
///
/// # Errors
///
/// Returns an error of kind [`io::ErrorKind::InvalidData`], and writes
/// nothing, if the response cannot be sent as it is: a status outside 100 to
/// 999, a header name that is not a single word, a header value with control
/// characters (such as a line break) or spaces at either end, a
/// `transfer-encoding` header, or a body over [`MAX_BODY`]. Also returns any
/// error from the writer.
pub fn write_response(writer: &mut impl Write, response: &Response) -> io::Result<()> {
    if !(100..=999).contains(&response.status) {
        return Err(bad("the status must be from 100 to 999"));
    }
    let first = format!("HTTP/1.1 {} {}", response.status, reason(response.status));
    write_message(writer, &first, &response.headers, &response.body)
}

/// Reads the header lines up to the empty line that ends them. Returns the
/// headers and the `content-length`, if there is one.
fn read_headers(reader: &mut impl BufRead) -> io::Result<(Headers, Option<usize>)> {
    let mut headers = Vec::new();
    let mut length = None;
    for _ in 0..=MAX_HEADERS {
        let line = read_line(reader)?;
        if line.is_empty() {
            return Ok((headers, length));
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
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(bad(
                "transfer-encoding is not supported, so chunked bodies are refused",
            ));
        }
        if name.eq_ignore_ascii_case("content-length") {
            if length.replace(parse_length(value)?).is_some() {
                return Err(bad("there is more than one content-length"));
            }
        } else if !name.eq_ignore_ascii_case("connection") {
            headers.push((name.to_owned(), value.to_owned()));
        }
    }
    Err(bad("there are more than 100 header lines"))
}

/// Parses a `content-length`: digits only, at most [`MAX_BODY`].
fn parse_length(value: &str) -> io::Result<usize> {
    // `parse` alone would also take a leading `+`.
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad("content-length is not a number"));
    }
    match value.parse::<usize>() {
        Ok(length) if length <= MAX_BODY => Ok(length),
        _ => Err(bad("the body is larger than 1 MiB")),
    }
}

/// Parses a status code: exactly three digits, from 100.
fn parse_status(code: &str) -> Option<u16> {
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    code.parse().ok().filter(|status| *status >= 100)
}

fn read_body(reader: &mut impl BufRead, length: usize) -> io::Result<Vec<u8>> {
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            cut_off()
        } else {
            error
        }
    })?;
    Ok(body)
}

fn read_to_close(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    // One byte over the limit shows that the body is too large.
    reader.take(MAX_BODY as u64 + 1).read_to_end(&mut body)?;
    if body.len() > MAX_BODY {
        return Err(bad("the body is larger than 1 MiB"));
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
    body: &[u8],
) -> io::Result<()> {
    if body.len() > MAX_BODY {
        return Err(bad("the body is larger than 1 MiB"));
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
        if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("content-length: ");
    head.push_str(&body.len().to_string());
    head.push_str("\r\nconnection: close\r\n\r\n");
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
        read_response(&mut &text[..])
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
            write_response(&mut bytes, &sent).unwrap();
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
            b"GET / HTTP/1.1\r\ncontent-length: 1048577\r\n\r\n",
            b"GET / HTTP/1.1\r\ncontent-length: 99999999999999999999999\r\n\r\n",
            b"GET / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n",
            b"GET / HTTP/1.1\r\nTransfer-Encoding: identity\r\n\r\n",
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
    fn exactly_100_headers_and_a_1_mib_body_are_allowed() {
        let text = format!(
            "POST / HTTP/1.1\r\n{}content-length: {MAX_BODY}\r\n\r\n{}",
            "a: b\r\n".repeat(99),
            "x".repeat(MAX_BODY)
        );
        let request = parse(text.as_bytes()).unwrap();
        assert_eq!((request.headers.len(), request.body.len()), (99, MAX_BODY));
    }

    #[test]
    fn a_cut_off_message_is_an_error_at_every_point() {
        let bytes = wire(&sample());
        for end in 0..bytes.len() {
            let error = parse(&bytes[..end]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "cut at {end}");
        }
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
            let error = write_response(&mut Vec::new(), &Response::new(status, "")).unwrap_err();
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
        )
        .unwrap();
        for good in [request, response] {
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
        thread::spawn(move || serve_up_to(&listener, handler, limit));
        address
    }

    /// Sends raw bytes and reads the reply.
    fn send_raw(address: SocketAddr, bytes: &[u8]) -> Response {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(bytes).unwrap();
        read_response(&mut BufReader::new(&stream)).unwrap()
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
        let response = read_response(&mut BufReader::new(&mut refused)).unwrap();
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
}
