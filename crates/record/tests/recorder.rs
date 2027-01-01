//! Records real traffic to a real file and reads it back.

use std::fs;
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};
use unblame_http::{Request, Response, send, serve};
use unblame_record::{Problem, Recorder, load};

/// A path for a new file. Each test uses its own name.
fn path(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    // It may be there from an earlier run.
    let _ = fs::remove_file(&path);
    path
}

fn start(handler: impl Fn(Request) -> Response + Send + Sync + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || serve(&listener, handler));
    address
}

/// A service that sends back what it got, so any change on the way shows.
fn echo(request: Request) -> Response {
    let mut response = Response::new(418, request.body);
    response.headers = request.headers;
    response.with_header("target", &format!("{} {}", request.method, request.path))
}

#[test]
fn the_caller_and_the_service_see_the_same_with_and_without_the_recorder() {
    let path = path("same.unblame");
    let direct = start(echo);
    let recorder = Recorder::create(&path).unwrap();
    let watched = recorder.watch("echo", direct).unwrap();

    let request = Request::post("/a?b=c", [0, 1, 254, 255])
        .with_header("host", "example")
        .with_header("X-Twice", "1")
        .with_header("x-twice", "2");
    let reply = send(direct, &request).unwrap();
    assert_eq!(send(watched, &request).unwrap(), reply);
    assert_eq!(recorder.finish().unwrap(), 1);

    let exchanges = load(&path).unwrap();
    assert_eq!(exchanges.len(), 1);
    assert_eq!(exchanges[0].service, "echo");
    assert_eq!(exchanges[0].request, request);
    assert_eq!(exchanges[0].reply, Ok(reply));
}

/// Starts a service that gives every caller these bytes.
fn start_raw(reply: &'static str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            unblame_http::read_request(&mut BufReader::new(&stream)).unwrap();
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    address
}

/// Sends bytes to an address and returns everything that comes back, until
/// the connection closes.
fn send_raw(address: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn chunked_traffic_is_passed_on_and_recorded_in_one_piece() {
    let path = path("chunked.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let service = start_raw(
        "HTTP/1.1 100 Continue\r\n\r\n\
         HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\none\r\n4\r\n two\r\n0\r\n\r\n",
    );
    let reply = send_raw(
        recorder.watch("files", service).unwrap(),
        "PUT /a HTTP/1.1\r\nHost: files\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n\
         2\r\nab\r\n1\r\nc\r\n0\r\n\r\n",
    );
    assert_eq!(
        reply,
        "HTTP/1.1 200 OK\r\ncontent-length: 7\r\nconnection: close\r\n\r\none two"
    );
    recorder.finish().unwrap();

    let exchanges = load(&path).unwrap();
    assert_eq!(exchanges.len(), 1);
    let request = Request::new("PUT", "/a").with_header("Host", "files");
    assert_eq!(exchanges[0].request, request.with_body("abc"));
    assert_eq!(exchanges[0].reply, Ok(Response::new(200, "one two")));
}

#[test]
fn a_reply_to_head_keeps_the_size_it_states() {
    let path = path("head.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let service = start_raw("HTTP/1.1 200 OK\r\nContent-Length: 5000000000\r\n\r\n");
    let address = recorder.watch("files", service).unwrap();
    assert_eq!(
        send_raw(
            address,
            "HEAD /large HTTP/1.1\r\nHost: files\r\nConnection: close\r\n\r\n"
        ),
        "HTTP/1.1 200 OK\r\ncontent-length: 5000000000\r\nconnection: close\r\n\r\n"
    );
    recorder.finish().unwrap();

    let reply = Response::new(200, "").with_header("Content-Length", "5000000000");
    assert_eq!(load(&path).unwrap()[0].reply, Ok(reply));
}

#[test]
fn two_requests_on_one_connection_are_two_exchanges_in_order() {
    let path = path("keep-alive.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let address = recorder.watch("echo", start(echo)).unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    // A connection that stays open by mistake fails the test here instead of
    // holding it up.
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    stream
        .write_all(b"POST /first HTTP/1.1\r\ncontent-length: 3\r\n\r\none")
        .unwrap();
    let first = unblame_http::read_response(&mut reader, "POST").unwrap();
    // The second request goes on the same connection, after the first reply.
    stream
        .write_all(b"GET /second HTTP/1.1\r\nconnection: close\r\n\r\n")
        .unwrap();
    let second = unblame_http::read_response(&mut reader, "GET").unwrap();
    let mut rest = Vec::new();
    assert_eq!(reader.read_to_end(&mut rest).unwrap(), 0);
    assert_eq!(first.header("target"), Some("POST /first"));
    assert_eq!(first.body, b"one");
    assert_eq!(second.header("target"), Some("GET /second"));
    assert_eq!(recorder.finish().unwrap(), 2);

    let exchanges = load(&path).unwrap();
    let seen: Vec<_> = exchanges
        .iter()
        .map(|exchange| (exchange.request.path.as_str(), exchange.start, exchange.end))
        .collect();
    assert_eq!(seen, [("/first", 0, 1), ("/second", 2, 3)]);
    assert_eq!(exchanges[0].request, Request::post("/first", "one"));
    assert_eq!(exchanges[0].reply, Ok(first));
    assert_eq!(exchanges[1].request, Request::new("GET", "/second"));
    assert_eq!(exchanges[1].reply, Ok(second));
}

#[test]
fn a_call_made_during_another_call_lies_inside_it() {
    let path = path("nested.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let inner = recorder.watch("inner", start(echo)).unwrap();
    let outer = start(move |request| send(inner, &request).unwrap());
    let outer = recorder.watch("outer", outer).unwrap();
    send(outer, &Request::new("GET", "/")).unwrap();
    recorder.finish().unwrap();

    let seen: Vec<_> = load(&path)
        .unwrap()
        .into_iter()
        .map(|exchange| (exchange.service, exchange.start, exchange.end))
        .collect();
    assert_eq!(
        seen,
        [("outer".to_owned(), 0, 3), ("inner".to_owned(), 1, 2)]
    );
}

#[test]
fn many_callers_at_once_are_all_recorded() {
    let path = path("many.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let address = recorder.watch("echo", start(echo)).unwrap();
    thread::scope(|scope| {
        for caller in 0..8 {
            scope.spawn(move || {
                for call in 0..10 {
                    let body = format!("{caller}-{call}");
                    let reply = send(address, &Request::post("/", body.clone())).unwrap();
                    assert_eq!(reply.body_text(), Some(&*body));
                }
            });
        }
    });
    assert_eq!(recorder.finish().unwrap(), 80);

    let exchanges = load(&path).unwrap();
    let mut bodies: Vec<_> = exchanges.iter().map(|e| &e.request.body).collect();
    bodies.sort();
    bodies.dedup();
    assert_eq!(bodies.len(), 80);
    // Every request and every reply has its own place in the order.
    let mut times: Vec<_> = exchanges.iter().flat_map(|e| [e.start, e.end]).collect();
    times.sort_unstable();
    assert_eq!(times, (0..160).collect::<Vec<_>>());
}

#[test]
fn a_service_that_does_not_answer_is_recorded() {
    let path = path("no-answer.unblame");
    // Nothing listens on this address once the listener is dropped.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let gone = listener.local_addr().unwrap();
    drop(listener);

    let recorder = Recorder::create(&path).unwrap();
    let address = recorder.watch("gone", gone).unwrap();
    let reply = send(address, &Request::new("GET", "/")).unwrap();
    assert_eq!(reply.status, 502);
    recorder.finish().unwrap();
    let reason = load(&path).unwrap()[0].reply.clone().unwrap_err();
    // The caller learns the reason too.
    assert_eq!(
        reply.body_text().unwrap(),
        format!("unblame could not pass on a reply from the service: {reason}")
    );
    assert!(!unblame_record::timed_out(&Err(reason)));
}

/// A service that waits this long before it answers.
fn slow(wait: Duration) -> SocketAddr {
    start(move |_| {
        thread::sleep(wait);
        Response::new(200, "late but fine")
    })
}

#[test]
fn a_slow_service_works_with_a_longer_timeout() {
    let path = path("slow.unblame");
    let recorder = Recorder::create(&path)
        .unwrap()
        .with_timeout(Duration::from_secs(3));
    let address = recorder
        .watch("slow", slow(Duration::from_millis(1500)))
        .unwrap();
    let reply = send(address, &Request::new("GET", "/report")).unwrap();
    assert_eq!(reply, Response::new(200, "late but fine"));
    recorder.finish().unwrap();
    assert_eq!(load(&path).unwrap()[0].reply, Ok(reply));
}

#[test]
fn a_reply_that_takes_too_long_names_timeout() {
    let path = path("too-slow.unblame");
    let recorder = Recorder::create(&path)
        .unwrap()
        .with_timeout(Duration::from_secs(1));
    let address = recorder
        .watch("slow", slow(Duration::from_millis(2500)))
        .unwrap();
    let started = Instant::now();
    let reply = send(address, &Request::new("GET", "/report")).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(reply.status, 502);
    recorder.finish().unwrap();
    let saved = load(&path).unwrap()[0].reply.clone();
    assert!(unblame_record::timed_out(&saved));
    assert_eq!(
        saved,
        Err("timed out: the server sent nothing for 1 second. A slow service needs a higher `timeout`.".to_owned())
    );
}

#[test]
fn a_stream_of_events_is_refused_with_a_reason() {
    let path = path("stream.unblame");
    let service = start(|_| {
        Response::new(200, "data: 1\n\n").with_header("content-type", "text/event-stream")
    });
    let recorder = Recorder::create(&path).unwrap();
    let address = recorder.watch("events", service).unwrap();
    let reply = send(address, &Request::new("GET", "/events")).unwrap();
    assert_eq!(reply.status, 502);
    assert!(
        reply
            .body_text()
            .unwrap()
            .contains("streams are not supported"),
        "{reply:?}"
    );
    assert!(
        reply
            .body_text()
            .unwrap()
            .starts_with("unblame could not pass on a reply from the service: "),
        "{reply:?}"
    );
    recorder.finish().unwrap();
    let reason = load(&path).unwrap()[0].reply.clone().unwrap_err();
    assert!(reason.contains("streams are not supported"), "{reason}");
}

/// The largest body that must pass, as the issue asks. Not `MAX_BODY`, so
/// these tests fail if the limit is lowered.
const SIXTEEN_MIB: usize = 16 * 1024 * 1024;

/// Bytes that are not all the same, so a piece that is lost or moved shows.
fn large_body(size: usize, seed: u8) -> Vec<u8> {
    (0..size)
        .map(|i| u8::try_from(i % 251).unwrap() ^ seed)
        .collect()
}

#[test]
fn a_request_and_a_reply_of_16_mib_are_passed_on_and_recorded() {
    let path = path("16-mib.unblame");
    let recorder = Recorder::create(&path).unwrap();
    // The reply is the request body turned around, so both directions
    // carry 16 MiB and any change on the way shows.
    let service = start(|request| {
        let mut body = request.body;
        body.reverse();
        Response::new(200, body)
    });
    let watched = recorder.watch("files", service).unwrap();

    let body = large_body(SIXTEEN_MIB, 1);
    let request = Request::post("/upload", body.clone()).with_header("host", "files");
    let reply = send(watched, &request).unwrap();
    let mut reversed = body;
    reversed.reverse();
    assert_eq!(reply, Response::new(200, reversed));
    assert_eq!(recorder.finish().unwrap(), 1);

    let exchanges = load(&path).unwrap();
    assert_eq!(exchanges.len(), 1);
    assert_eq!(exchanges[0].request, request);
    assert_eq!(exchanges[0].reply, Ok(reply));
}

#[test]
fn a_body_over_16_mib_is_refused_with_its_limit_and_recorded() {
    let path = path("over-16-mib.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let over = SIXTEEN_MIB + 1;

    // A request over the limit never reaches the service.
    let watched = recorder.watch("echo", start(echo)).unwrap();
    let reply = send_raw(
        watched,
        &format!("POST / HTTP/1.1\r\ncontent-length: {over}\r\n\r\n"),
    );
    assert!(reply.starts_with("HTTP/1.1 400 "), "{reply}");
    assert!(reply.ends_with("the body is larger than 16 MiB"), "{reply}");

    // A reply over the limit is not passed on. The caller gets 502, and the
    // recording says why.
    let reply = format!("HTTP/1.1 200 OK\r\ncontent-length: {over}\r\n\r\n");
    let service = start_raw(Box::leak(reply.into_boxed_str()));
    let watched = recorder.watch("big", service).unwrap();
    let reply = send(watched, &Request::new("GET", "/")).unwrap();
    assert_eq!(reply.status, 502);
    // The service did answer, so the body must not say that it did not.
    assert_eq!(
        reply.body_text(),
        Some("unblame could not pass on a reply from the service: the body is larger than 16 MiB")
    );
    assert_eq!(recorder.finish().unwrap(), 1);
    let exchanges = load(&path).unwrap();
    assert_eq!(
        exchanges[0].reply,
        Err("the body is larger than 16 MiB".to_owned())
    );
}

#[test]
fn traffic_after_the_end_passes_but_is_not_recorded() {
    let path = path("after.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let address = recorder.watch("echo", start(echo)).unwrap();
    assert_eq!(recorder.finish().unwrap(), 0);
    let reply = send(address, &Request::new("GET", "/")).unwrap();
    assert_eq!(reply.status, 418);
    assert_eq!(load(&path).unwrap(), []);
}

#[test]
fn a_recording_that_was_never_finished_is_cut_off() {
    let path = path("not-finished.unblame");
    let recorder = Recorder::create(&path).unwrap();
    let address = recorder.watch("echo", start(echo)).unwrap();
    send(address, &Request::new("GET", "/")).unwrap();
    drop(recorder);
    let error = load(&path).unwrap_err();
    assert!(matches!(error.problem, Problem::CutOff));
    assert_eq!(error.complete.len(), 1);
}

#[test]
fn a_recording_is_never_overwritten() {
    let path = path("twice.unblame");
    Recorder::create(&path).unwrap().finish().unwrap();
    let before = fs::read(&path).unwrap();
    assert!(Recorder::create(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
#[cfg(unix)]
fn only_the_current_user_can_read_a_recording() {
    use std::os::unix::fs::PermissionsExt;
    let path = path("private.unblame");
    let _recorder = Recorder::create(&path).unwrap();
    let mode = || fs::metadata(&path).unwrap().permissions().mode();
    let created = mode();
    // Setting the mode by hand must change nothing. Comparing like this also
    // works on Windows drives in WSL, which show one mode for every file.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(created, mode());
}
