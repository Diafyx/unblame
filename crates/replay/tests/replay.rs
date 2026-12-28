//! Replays small recordings against services that run in the test.

use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use unblame_http::{Request, Response};
use unblame_record::{Exchange, Recorder};
use unblame_replay::{Answer, Reply, failed, replay};

/// Starts a service that answers with the path it was asked for, and `500`
/// for `/broken`. Returns its address and the requests it gets.
fn service() -> (SocketAddr, Receiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, requests) = mpsc::channel();
    thread::spawn(move || {
        unblame_http::serve(&listener, move |request| {
            let status = if request.path == "/broken" { 500 } else { 200 };
            let response = Response::new(status, request.path.clone());
            sender.send(request).unwrap();
            response
        })
    });
    (address, requests)
}

fn exchange(service: &str, start: u64, request: Request, reply: Reply) -> Exchange {
    Exchange {
        service: service.to_owned(),
        start,
        end: start + 1,
        request,
        reply,
    }
}

fn answer(recorded: Reply, replayed: Reply) -> Answer {
    Answer {
        request: Request::new("GET", "/"),
        recorded,
        replayed,
    }
}

#[test]
fn only_the_customer_requests_are_sent_again_in_their_first_order() {
    let (address, requests) = service();
    let order = |path| Request::post(path, [0, 0xff]).with_header("X-Order-Id", "7");
    let ok = |body: &str| Ok(Response::new(200, body));
    // Not in order, and with a call between services in the middle.
    let recording = [
        exchange("shop", 6, order("/third"), ok("/third")),
        exchange("shop", 0, order("/first"), ok("/first")),
        exchange("stock", 1, order("/reserve"), ok("/reserve")),
        exchange("shop", 4, order("/broken"), ok("/broken")),
    ];
    let answers = replay(&recording, "shop", address).unwrap();

    let paths: Vec<_> = answers.iter().map(|answer| &*answer.request.path).collect();
    assert_eq!(paths, ["/first", "/broken", "/third"]);
    let differs: Vec<_> = answers.iter().map(Answer::differs).collect();
    assert_eq!(differs, [false, true, false]);
    assert_eq!(answers[1].recorded, ok("/broken"));
    assert_eq!(answers[1].replayed, Ok(Response::new(500, "/broken")));

    // The service got the same requests, and nothing else.
    let host = address.to_string();
    let sent: Vec<_> = requests.try_iter().collect();
    let expected =
        ["/first", "/broken", "/third"].map(|path| order(path).with_header("host", &host));
    assert_eq!(sent, expected);
}

#[test]
fn the_address_in_a_recorded_request_is_never_contacted() {
    let (copy, copy_requests) = service();
    // This stands for the real system that the recording was made on.
    let real = TcpListener::bind("127.0.0.1:0").unwrap();
    let old_host = real.local_addr().unwrap().to_string();
    let request = Request::new("GET", "/stock").with_header("host", &old_host);
    let reply = Ok(Response::new(200, "/stock"));
    let recording = [exchange("shop", 0, request.clone(), reply)];

    let answers = replay(&recording, "shop", copy).unwrap();
    assert!(!answers[0].differs());
    // Sent as it was recorded, with the old address still in it.
    assert_eq!(copy_requests.try_iter().collect::<Vec<_>>(), [request]);
    real.set_nonblocking(true).unwrap();
    assert_eq!(real.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

/// The largest body that must pass, as the issue asks. Not `MAX_BODY`, so
/// this test fails if the limit is lowered.
const SIXTEEN_MIB: usize = 16 * 1024 * 1024;

/// Records a request and a reply of 16 MiB each, reads the file back, and
/// replays it against a fresh service that answers the same way.
#[test]
fn a_request_and_a_reply_of_16_mib_are_recorded_and_replayed() {
    let began = Instant::now();
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("replay-16-mib.unblame");
    let _ = std::fs::remove_file(&path);
    let reversing = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            unblame_http::serve(&listener, |request| {
                let mut body = request.body;
                body.reverse();
                Response::new(200, body)
            })
        });
        address
    };
    let body: Vec<u8> = (0..SIXTEEN_MIB)
        .map(|i| u8::try_from(i % 253).unwrap())
        .collect();
    let request = Request::post("/upload", body).with_header("host", "files");

    let recorder = Recorder::create(&path).unwrap();
    let watched = recorder.watch("files", reversing()).unwrap();
    unblame_http::send(watched, &request).unwrap();
    recorder.finish().unwrap();
    let recording = unblame_record::load(&path).unwrap();
    assert_eq!(recording[0].request, request);

    let answers = replay(&recording, "files", reversing()).unwrap();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].request, request);
    assert!(!answers[0].differs());
    assert_eq!(
        answers[0].replayed.as_ref().unwrap().body.len(),
        SIXTEEN_MIB
    );
    // Far more than it takes. Work that grows with the square of the size
    // would take much longer.
    assert!(
        began.elapsed() < Duration::from_secs(60),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn a_head_request_can_be_replayed() {
    let (address, requests) = service();
    let size = |size| Ok(Response::new(200, "").with_header("content-length", size));
    let head = |path| Request::new("HEAD", path).with_header("host", "shop");
    let recording = [
        exchange("shop", 0, head("/pen"), size("4")),
        exchange("shop", 2, head("/lamp"), size("4")),
    ];
    // The service answers with the path, so the second size is 5 now.
    let answers = replay(&recording, "shop", address).unwrap();
    assert_eq!(answers[1].replayed, size("5"));
    let differs: Vec<_> = answers.iter().map(Answer::differs).collect();
    assert_eq!(differs, [false, true]);
    assert!(!failed(&answers[0].replayed));
    let sent: Vec<_> = requests.try_iter().collect();
    assert_eq!(sent, [head("/pen"), head("/lamp")]);
}

#[test]
fn a_replay_refuses_addresses_outside_this_machine() {
    let request = Request::new("GET", "/");
    let recording = [exchange("shop", 0, request, Ok(Response::new(200, "")))];
    // These addresses are set aside for documentation, so nobody has them.
    for address in ["192.0.2.1:80", "[2001:db8::1]:80", "0.0.0.0:80"] {
        let error = replay(&recording, "shop", address.parse().unwrap()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            format!("{address} is not on this machine")
        );
    }
}

#[test]
fn a_recording_without_customer_requests_is_an_error() {
    let (address, requests) = service();
    let request = Request::new("GET", "/");
    let recording = [exchange("stock", 0, request, Ok(Response::new(200, "/")))];
    for recording in [&[][..], &recording] {
        let error = replay(recording, "shop", address).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "the recording has no request to shop");
    }
    assert_eq!(requests.try_iter().count(), 0);
}

#[test]
fn a_missing_reply_is_an_answer_and_the_replay_goes_on() -> io::Result<()> {
    // Nothing listens on this port any more.
    let address = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let request = Request::new("GET", "/");
    let recording = [
        exchange("shop", 0, request.clone(), Ok(Response::new(200, "/"))),
        exchange("shop", 2, request, Err("connection reset".to_owned())),
    ];
    let answers = replay(&recording, "shop", address)?;
    assert_eq!(answers.len(), 2);
    assert!(answers.iter().all(|answer| failed(&answer.replayed)));
    assert!(answers[0].differs());
    // No reply then and no reply now, even if the reason is not the same.
    assert_ne!(answers[1].recorded, answers[1].replayed);
    assert!(!answers[1].differs());
    Ok(())
}

#[test]
fn replies_differ_in_status_body_or_headers() {
    let reply = || Response::new(200, "fine").with_header("Set-Cookie", "a=1");
    let recorded = || Ok(reply().with_header("Date", "Mon, 14 Dec 2026 10:00:00 GMT"));

    // Another date, another order and other letter case mean nothing.
    let same = Response::new(200, "fine")
        .with_header("date", "Tue, 15 Dec 2026 11:11:11 GMT")
        .with_header("set-cookie", "a=1");
    assert!(!answer(recorded(), Ok(same)).differs());

    for other in [
        Response::new(201, "fine").with_header("Set-Cookie", "a=1"),
        Response::new(200, "Fine").with_header("Set-Cookie", "a=1"),
        Response::new(200, "fine").with_header("Set-Cookie", "A=1"),
        Response::new(200, "fine"),
        reply().with_header("Set-Cookie", "b=2"),
    ] {
        assert!(answer(recorded(), Ok(other.clone())).differs(), "{other:?}");
    }
    assert!(answer(recorded(), Err("timed out".to_owned())).differs());
    assert!(answer(Err("timed out".to_owned()), recorded()).differs());

    // Two headers with one name are read in order.
    let cookies = |one, two| {
        Ok(Response::new(200, "")
            .with_header("set-cookie", one)
            .with_header("set-cookie", two))
    };
    assert!(answer(cookies("a=1", "a=2"), cookies("a=2", "a=1")).differs());
}

#[test]
fn only_a_server_error_or_no_reply_is_a_failure() {
    for (status, expected) in [(200, false), (302, false), (409, false), (499, false)]
        .into_iter()
        .chain([(500, true), (502, true), (599, true)])
    {
        assert_eq!(failed(&Ok(Response::new(status, ""))), expected, "{status}");
    }
    assert!(failed(&Err("connection refused".to_owned())));
}

#[test]
fn a_replay_waits_as_long_as_it_is_told() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        unblame_http::serve(&listener, |_| {
            thread::sleep(Duration::from_millis(1500));
            Response::new(200, "report")
        })
    });
    let report = Request::new("GET", "/report");
    let recording = [exchange(
        "shop",
        0,
        report,
        Ok(Response::new(200, "report")),
    )];

    let answers =
        unblame_replay::replay_with_timeout(&recording, "shop", address, Duration::from_secs(3))
            .unwrap();
    assert_eq!(answers[0].replayed, Ok(Response::new(200, "report")));

    let answers =
        unblame_replay::replay_with_timeout(&recording, "shop", address, Duration::from_secs(1))
            .unwrap();
    assert!(unblame_record::timed_out(&answers[0].replayed));
    assert!(failed(&answers[0].replayed));
    let reason = answers[0].replayed.clone().unwrap_err();
    assert!(reason.contains("`timeout`"), "{reason}");
}
