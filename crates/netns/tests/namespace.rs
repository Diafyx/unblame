//! Tests a namespace from the outside, the way unblame uses it.
//!
//! The test has its own main function, because it starts copies of itself:
//! `holder` runs the holder, and `inside` is a small program that runs in
//! the namespace. Each test is a function in the list in `main`.

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::process::{Child, ChildStdout, Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use unblame_netns::Namespace;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("holder") => {
            unblame_netns::run_holder();
            return ExitCode::SUCCESS;
        }
        Some("inside") => {
            inside(&args[1..]);
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let tests: [(&str, fn()); 5] = [
        (
            "a_program_inside_cannot_reach_out",
            a_program_inside_cannot_reach_out,
        ),
        (
            "the_caller_reaches_programs_inside",
            the_caller_reaches_programs_inside,
        ),
        (
            "programs_inside_have_no_extra_rights",
            programs_inside_have_no_extra_rights,
        ),
        (
            "the_holder_ends_with_the_namespace",
            the_holder_ends_with_the_namespace,
        ),
        (
            "a_refused_namespace_is_an_error",
            a_refused_namespace_is_an_error,
        ),
    ];
    // `cargo test` may pass a filter and options. A filter picks tests by
    // name, like the normal test runner does.
    let filter: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    let mut ran = 0;
    for (name, test) in tests {
        if filter.is_empty() || filter.iter().any(|wanted| name.contains(wanted.as_str())) {
            println!("test {name} ...");
            test();
            println!("test {name} ... ok");
            ran += 1;
        }
    }
    println!("test result: ok. {ran} passed");
    ExitCode::SUCCESS
}

/// The program inside. It listens on 127.0.0.1, prints its address, tries to
/// connect to each address it was given and prints how that went, prints
/// its rights and user id, then answers every line it gets with the same
/// line, until its input closes. After the line `bye` it closes the
/// connection, like a web server after its reply.
fn inside(targets: &[String]) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", listener.local_addr().unwrap());
    for target in targets {
        let address: SocketAddr = target.parse().unwrap();
        match TcpStream::connect_timeout(&address, Duration::from_secs(2)) {
            Ok(_) => println!("{target} connected"),
            Err(error) => println!("{target} failed: {error}"),
        }
    }
    let status = fs::read_to_string("/proc/self/status").unwrap();
    for line in status.lines() {
        if line.starts_with("CapEff:") || line.starts_with("Uid:") {
            println!("{line}");
        }
    }
    println!("done");
    thread::spawn(move || {
        for caller in listener.incoming() {
            let Ok(caller) = caller else { continue };
            thread::spawn(move || {
                let mut writer = caller.try_clone().unwrap();
                for line in BufReader::new(caller).lines() {
                    let Ok(line) = line else { break };
                    if writeln!(writer, "{line}").is_err() || line == "bye" {
                        break;
                    }
                }
            });
        }
    });
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
}

fn this_program() -> Command {
    Command::new(env::current_exe().unwrap())
}

fn holder() -> Command {
    let mut command = this_program();
    command.arg("holder");
    command
}

fn start() -> Namespace {
    Namespace::start(holder()).expect("this test needs a system that allows network namespaces")
}

/// Starts the program inside, or outside without a namespace, and reads its
/// output up to `done`.
fn run_inside(
    namespace: Option<&Namespace>,
    targets: &[String],
) -> (Child, SocketAddr, Vec<String>) {
    let mut command = this_program();
    command
        .arg("inside")
        .args(targets)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = match namespace {
        Some(namespace) => namespace.spawn(command).unwrap(),
        None => command.spawn().unwrap(),
    };
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let address = read(&mut output).parse().unwrap();
    let mut lines = Vec::new();
    loop {
        let line = read(&mut output);
        if line == "done" {
            break;
        }
        lines.push(line);
    }
    (child, address, lines)
}

fn read(output: &mut BufReader<ChildStdout>) -> String {
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    line.trim_end().to_owned()
}

fn stop(mut child: Child) {
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// The address of this machine on its network, if it has one.
fn machine_address() -> Option<std::net::IpAddr> {
    // Connecting a UDP socket sends nothing. It only picks the route.
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Every connection that arrived at the listener within a moment.
fn arrived(listener: &TcpListener) -> usize {
    listener.set_nonblocking(true).unwrap();
    let mut count = 0;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(500) {
        match listener.accept() {
            Ok(_) => count += 1,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("{error}"),
        }
    }
    count
}

fn a_program_inside_cannot_reach_out() {
    // Another program on this machine, on every address of it.
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut reachable = vec![format!("127.0.0.1:{port}")];
    if let Some(ip) = machine_address() {
        reachable.push(SocketAddr::new(ip, port).to_string());
    }
    // An address of another machine, which is never used on a real network.
    let mut targets = reachable.clone();
    targets.push("192.0.2.1:80".to_owned());

    // Outside, the same program reaches the listener, so the test can fail.
    let (child, _, lines) = run_inside(None, &reachable);
    for target in &reachable {
        assert!(lines.contains(&format!("{target} connected")), "{lines:?}");
    }
    stop(child);
    assert_eq!(arrived(&listener), reachable.len());

    let namespace = start();
    let (child, _, lines) = run_inside(Some(&namespace), &targets);
    for target in &targets {
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(&format!("{target} failed: "))),
            "{target} in {lines:?}"
        );
    }
    let own = fs::read_link("/proc/self/ns/net").unwrap();
    let theirs = fs::read_link(format!("/proc/{}/ns/net", child.id())).unwrap();
    assert_ne!(own, theirs, "the program runs in another network namespace");
    stop(child);
    assert_eq!(arrived(&listener), 0, "nothing arrived from inside");
}

fn the_caller_reaches_programs_inside() {
    let namespace = start();
    let (first, address, _) = run_inside(Some(&namespace), &[]);

    // Two programs in one namespace reach each other.
    let (second, _, lines) = run_inside(Some(&namespace), &[address.to_string()]);
    assert_eq!(lines[0], format!("{address} connected"));
    stop(second);

    // The caller reaches it through the holder, and through a forward.
    let talk = |mut stream: TcpStream| {
        stream.write_all(b"hello\n").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert_eq!(line, "hello\n");
    };
    talk(namespace.connect(address).unwrap());
    let forward = namespace.forward(address).unwrap();
    assert!(forward.address().ip().is_loopback());
    for _ in 0..3 {
        talk(TcpStream::connect(forward.address()).unwrap());
    }
    // When the program inside closes, the caller sees the end.
    let mut stream = TcpStream::connect(forward.address()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(b"bye\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert_eq!(reply, "bye\n");

    // Nothing listens on a port: refused, like a normal connection.
    let error = namespace
        .connect("127.0.0.1:1".parse().unwrap())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused, "{error}");
    // Only the loopback interface exists inside.
    let error = namespace
        .connect("192.0.2.1:80".parse().unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("not on the loopback"), "{error}");

    stop(first);
    // With nothing inside, the forward closes the caller's connection.
    let mut stream = TcpStream::connect(forward.address()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut rest = Vec::new();
    assert_eq!(stream.read_to_end(&mut rest).unwrap(), 0);
    drop(forward);
}

fn programs_inside_have_no_extra_rights() {
    let namespace = start();
    let (child, _, lines) = run_inside(Some(&namespace), &[]);
    stop(child);
    let own = fs::read_to_string("/proc/self/status").unwrap();
    let own_uid = own.lines().find(|line| line.starts_with("Uid:")).unwrap();
    assert!(lines.contains(&own_uid.to_owned()), "same user: {lines:?}");
    assert!(
        lines.contains(&"CapEff:\t0000000000000000".to_owned()),
        "no rights: {lines:?}"
    );
}

fn the_holder_ends_with_the_namespace() {
    let namespace = start();
    let holder = format!("/proc/{}", namespace.holder_id());
    assert!(fs::metadata(&holder).is_ok());
    drop(namespace);
    assert!(fs::metadata(&holder).is_err(), "{holder} is still there");
}

/// Whether this system lets a normal user make a network namespace.
fn allowed() -> bool {
    Command::new("unshare")
        .args(["--user", "--net", "true"])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn a_refused_namespace_is_an_error() {
    // Inside a user namespace of the test's own, the test may set how many
    // more can be made, and sets it to none. On a system that allows no
    // namespace at all, the holder runs as it is.
    let error = if allowed() {
        let mut command = Command::new("unshare");
        command.args([
            "--user",
            "--map-root-user",
            "sh",
            "-c",
            "echo 0 > /proc/sys/user/max_user_namespaces && exec \"$0\" holder",
        ]);
        command.arg(env::current_exe().unwrap());
        Namespace::start(command).err()
    } else {
        Namespace::start(holder()).err()
    };
    let error = error.expect("the namespace was refused").to_string();
    assert!(
        error.starts_with("could not make a user and network namespace: "),
        "{error}"
    );
}
