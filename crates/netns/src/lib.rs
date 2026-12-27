//! Runs programs in a Linux network namespace of their own, so that they
//! cannot reach other machines or other programs on this one. It needs no
//! root rights: a normal user may make a network namespace inside a user
//! namespace of its own, if the system allows that.
//!
//! A [`Namespace`] is kept alive by a small helper process, the holder. The
//! holder makes the namespace, and then is the only way in:
//!
//! ```text
//!  this machine           | the namespace (only 127.0.0.1 and ::1)
//!                         |
//!  caller --> [Forward] --+--> holder --> service A <--> service B
//!                         |
//! ```
//!
//! - [`Namespace::spawn`] starts a program inside. All programs of one
//!   namespace share its loopback interface, so they can call each other.
//! - [`Namespace::connect`] opens a connection to a program inside. The
//!   holder makes the connection inside and passes the bytes on.
//! - [`Namespace::forward`] listens on 127.0.0.1 outside, and passes every
//!   connection on to one address inside. It gives programs outside, which
//!   only know addresses, a way in.
//!
//! Nothing inside can open a connection to the outside: there is no route.
//! What the namespace does not stop is a program that reaches out without the
//! network, for example through a Unix socket in a folder it can open.
//!
//! The holder is a program too, so the caller decides how to start it. It
//! must call [`run_holder`] first thing, before it starts a thread. A
//! program usually does that from a hidden command line argument.
//!
//! All unsafe code of unblame is in the `sys` module of this crate.

// The workspace denies unsafe code. This module is the one place that may
// use it, for the few system calls that the standard library does not offer.
#[allow(unsafe_code)]
mod sys;

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::process::{self, Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How long the holder may take to make the namespace.
const START_WAIT: Duration = Duration::from_secs(10);

/// How long a connection through the holder may take to open.
const CONNECT_WAIT: Duration = Duration::from_secs(5);

/// The longest first line of a connection to the holder.
const MAX_LINE: usize = 200;

/// A network namespace with its holder. The holder ends, and with it the way
/// in, when this is dropped.
pub struct Namespace {
    holder: Child,
    /// The holder ends when this closes, also if the program that owns the
    /// namespace is killed.
    input: Option<ChildStdin>,
    user: File,
    net: File,
    gateway: Gateway,
}

/// Where the holder takes connections, and the secret it wants first, so
/// that other programs on this machine cannot use it.
#[derive(Clone)]
struct Gateway {
    address: SocketAddr,
    secret: String,
}

impl Namespace {
    /// Starts the holder with `holder`, a command that runs [`run_holder`],
    /// and waits until the namespace is ready. The holder runs in a process
    /// group of its own, so that Ctrl-C in a terminal does not reach it
    /// before the program that owns it.
    ///
    /// # Errors
    ///
    /// If the holder cannot start, or the system does not allow the
    /// namespace. The error then says why.
    pub fn start(mut holder: Command) -> io::Result<Self> {
        let secret = secret()?;
        let mut process = holder
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let mut input = process.stdin.take();
        // The secret goes to the holder through its input, never through
        // output that could end up in a log.
        let told = input
            .as_mut()
            .map(|input| input.write_all(format!("{secret}\n").as_bytes()));
        let line = process.stdout.take().map(first_line);
        let opened = match told {
            Some(Ok(())) => open(&process, line, secret),
            _ => Err(io::Error::other("could not give the holder its secret")),
        };
        match opened {
            Ok((user, net, gateway)) => Ok(Self {
                holder: process,
                input,
                user,
                net,
                gateway,
            }),
            Err(error) => {
                drop(input);
                let _ = process.kill();
                let _ = process.wait();
                Err(error)
            }
        }
    }

    /// The process id of the holder.
    #[must_use]
    pub fn holder_id(&self) -> u32 {
        self.holder.id()
    }

    /// Starts `command` with its program inside the namespace.
    ///
    /// # Errors
    ///
    /// If the program cannot start, like [`Command::spawn`].
    pub fn spawn(&self, command: Command) -> io::Result<Child> {
        sys::spawn_in(command, &self.user, &self.net)
    }

    /// Opens a connection to `address` inside the namespace. Only addresses
    /// on the loopback interface exist there.
    ///
    /// # Errors
    ///
    /// If the holder is gone, if the address is not on the loopback
    /// interface, or if nothing listens there. In the last case the error is
    /// of the kind [`io::ErrorKind::ConnectionRefused`], as for a normal
    /// connection.
    pub fn connect(&self, address: SocketAddr) -> io::Result<TcpStream> {
        self.gateway.connect(address)
    }

    /// Listens on a free port of 127.0.0.1 outside, and passes every
    /// connection on to `address` inside, until the [`Forward`] is dropped.
    ///
    /// # Errors
    ///
    /// If no port is free outside.
    pub fn forward(&self, address: SocketAddr) -> io::Result<Forward> {
        Forward::start(self.gateway.clone(), address)
    }
}

/// Reads the holder's first line, and opens its namespaces.
fn open(
    process: &Child,
    line: Option<mpsc::Receiver<String>>,
    secret: String,
) -> io::Result<(File, File, Gateway)> {
    let line = line
        .and_then(|line| line.recv_timeout(START_WAIT).ok())
        .ok_or_else(|| io::Error::other("the holder of the namespace did not answer"))?;
    let mut words = line.splitn(2, ' ');
    let gateway = match (words.next(), words.next()) {
        (Some("ready"), Some(address)) => Gateway {
            address: address.parse().map_err(io::Error::other)?,
            secret,
        },
        (Some("error"), _) => {
            return Err(io::Error::other(
                line.trim_start_matches("error ").to_owned(),
            ));
        }
        _ => return Err(io::Error::other(format!("the holder said `{line}`"))),
    };
    let pid = process.id();
    let user = File::open(format!("/proc/{pid}/ns/user"))?;
    let net = File::open(format!("/proc/{pid}/ns/net"))?;
    // Never let a program start on the network of this machine by mistake.
    if net.metadata()?.ino() == std::fs::metadata("/proc/self/ns/net")?.ino() {
        return Err(io::Error::other(
            "the holder is not in a namespace of its own",
        ));
    }
    Ok((user, net, gateway))
}

impl Drop for Namespace {
    fn drop(&mut self) {
        // The holder ends when its input closes.
        drop(self.input.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && matches!(self.holder.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.holder.kill();
        let _ = self.holder.wait();
    }
}

/// Reads the first line of the holder's output in a thread, so that the
/// wait for it can end.
fn first_line(output: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        if BufReader::new(output)
            .take(1000)
            .read_line(&mut line)
            .is_ok()
        {
            let _ = sender.send(line.trim_end().to_owned());
        }
    });
    receiver
}

impl Gateway {
    fn connect(&self, address: SocketAddr) -> io::Result<TcpStream> {
        let mut stream = TcpStream::connect_timeout(&self.address, CONNECT_WAIT)?;
        stream.set_read_timeout(Some(CONNECT_WAIT))?;
        stream.set_write_timeout(Some(CONNECT_WAIT))?;
        stream.write_all(format!("{} {address}\n", self.secret).as_bytes())?;
        let answer = read_line(&mut stream)?;
        match answer.split_once(' ') {
            None if answer == "ok" => {
                stream.set_read_timeout(None)?;
                stream.set_write_timeout(None)?;
                Ok(stream)
            }
            Some(("error", text)) => Err(io::Error::new(error_kind(text), text.to_owned())),
            _ => Err(io::Error::other(format!("the holder said `{answer}`"))),
        }
    }
}

/// The kind of error that the holder names, so that a caller can tell a
/// refused connection from other problems.
fn error_kind(text: &str) -> io::ErrorKind {
    if text.starts_with("refused") {
        io::ErrorKind::ConnectionRefused
    } else {
        io::ErrorKind::Other
    }
}

/// Reads one line, without its end, byte by byte: what follows the line
/// belongs to the connection and must not be read here.
fn read_line(stream: &mut TcpStream) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        if stream.read(&mut byte)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if byte[0] == b'\n' {
            break;
        }
        if line.len() == MAX_LINE {
            return Err(io::Error::other("the first line is too long"));
        }
        line.push(byte[0]);
    }
    String::from_utf8(line).map_err(io::Error::other)
}

/// Passes bytes both ways until both sides are done.
fn relay(one: TcpStream, other: TcpStream) {
    let (Ok(mut one_reader), Ok(mut other_reader)) = (one.try_clone(), other.try_clone()) else {
        return;
    };
    let mut one_writer = one;
    let mut other_writer = other;
    let there = thread::spawn(move || {
        let _ = io::copy(&mut one_reader, &mut other_writer);
        let _ = other_writer.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut other_reader, &mut one_writer);
    let _ = one_writer.shutdown(Shutdown::Write);
    let _ = there.join();
}

/// A listener outside that passes every connection on to one address inside
/// a namespace. It stops when dropped. Connections that are open then go on
/// until one side closes.
pub struct Forward {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Forward {
    fn start(gateway: Gateway, inside: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for caller in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(caller) = caller else { continue };
                let gateway = gateway.clone();
                thread::spawn(move || {
                    // A failed connection closes the caller's, as if nothing
                    // listened.
                    if let Ok(service) = gateway.connect(inside) {
                        relay(caller, service);
                    }
                });
            }
        });
        Ok(Self {
            address,
            stop,
            thread: Some(thread),
        })
    }

    /// The address outside, on 127.0.0.1.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the listener up, so it sees that it must stop.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The holder: reads its secret from the first line of its input, makes the
/// namespace, says so on its first line of output, and passes connections
/// in until its input closes. Then the process ends.
///
/// Call it first thing in the holder process, before any thread starts. If
/// the system does not allow the namespace, the first line says why, and
/// this returns.
pub fn run_holder() {
    let mut secret = String::new();
    if io::stdin().read_line(&mut secret).is_err() || secret.trim_end().is_empty() {
        return println!("error the holder got no secret");
    }
    let secret = secret.trim_end().to_owned();
    // Made before the namespace, so that it listens on this machine.
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(listener) => listener,
        Err(error) => return println!("error could not listen: {error}"),
    };
    if let Err(error) = sys::enter_new() {
        return println!("error {error}");
    }
    let address = match listener.local_addr() {
        Ok(address) => address,
        Err(error) => return println!("error could not read the address of the holder: {error}"),
    };
    println!("ready {address}");
    thread::spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        process::exit(0);
    });
    let secret = Arc::new(secret);
    for caller in listener.incoming() {
        let Ok(caller) = caller else { continue };
        let secret = Arc::clone(&secret);
        thread::spawn(move || pass_in(caller, &secret));
    }
}

/// Serves one connection to the holder: reads where it goes, connects there
/// inside the namespace, answers `ok` or `error <why>`, and passes the bytes.
fn pass_in(mut caller: TcpStream, secret: &str) {
    let _ = caller.set_read_timeout(Some(CONNECT_WAIT));
    let Ok(line) = read_line(&mut caller) else {
        return;
    };
    let Some((given, target)) = line.split_once(' ') else {
        return;
    };
    // Others on this machine get no answer at all.
    if given != secret {
        return;
    }
    let answer = match open_inside(target) {
        Ok(service) => {
            if caller.write_all(b"ok\n").is_ok() && caller.set_read_timeout(None).is_ok() {
                relay(caller, service);
            }
            return;
        }
        Err(error) => error,
    };
    let _ = caller.write_all(format!("error {answer}\n").as_bytes());
}

/// Connects to an address inside the namespace.
fn open_inside(target: &str) -> Result<TcpStream, String> {
    let address: SocketAddr = target
        .parse()
        .map_err(|_| format!("`{target}` is not an address"))?;
    if !address.ip().is_loopback() {
        return Err(format!(
            "{address} is not on the loopback interface, which is all there is here"
        ));
    }
    match TcpStream::connect_timeout(&address, CONNECT_WAIT) {
        // If nothing listens on a port, a connection to it can now and then
        // connect to itself. That is not a program, so it counts as refused.
        Ok(stream) if stream.local_addr().ok() == Some(address) => {
            Err(format!("refused: nothing listens on {address}"))
        }
        Ok(stream) => Ok(stream),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            Err(format!("refused: nothing listens on {address}"))
        }
        Err(error) => Err(format!("could not connect to {address}: {error}")),
    }
}

/// A random secret of 128 bits, from the system's random source, which is
/// made for secrets. Other programs on this machine cannot guess it.
fn secret() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut text = String::new();
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses_exist_inside() {
        for wrong in ["10.0.0.5:80", "192.0.2.1:80", "[2001:db8::1]:80"] {
            let error = open_inside(wrong).err().unwrap();
            assert!(error.contains("not on the loopback interface"), "{error}");
        }
        for wrong in ["x", "", "127.0.0.1"] {
            let error = open_inside(wrong).err().unwrap();
            assert!(error.contains("is not an address"), "{error}");
        }
    }

    #[test]
    fn the_holder_lets_in_only_who_knows_the_secret() {
        let holder = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway = Gateway {
            address: holder.local_addr().unwrap(),
            secret: "right".to_owned(),
        };
        thread::spawn(move || {
            for caller in holder.incoming() {
                let caller = caller.unwrap();
                thread::spawn(move || pass_in(caller, "right"));
            }
        });
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = service.local_addr().unwrap();

        // With the secret, the bytes pass both ways, and the end too.
        let mut caller = gateway.connect(address).unwrap();
        let (mut reached, _) = service.accept().unwrap();
        caller.write_all(b"ping").unwrap();
        caller.shutdown(Shutdown::Write).unwrap();
        let mut got = String::new();
        reached.read_to_string(&mut got).unwrap();
        assert_eq!(got, "ping");
        reached.write_all(b"pong").unwrap();
        drop(reached);
        got.clear();
        caller.read_to_string(&mut got).unwrap();
        assert_eq!(got, "pong");

        // Without it, no answer, and nothing arrives.
        let wrong = Gateway {
            secret: "wrong".to_owned(),
            ..gateway.clone()
        };
        let error = wrong.connect(address).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "{error}");
        service.set_nonblocking(true).unwrap();
        assert!(service.accept().is_err(), "a connection arrived");

        // Nothing listens: refused.
        drop(service);
        let error = gateway.connect(address).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused, "{error}");
    }

    #[test]
    fn secrets_differ() {
        let (one, two) = (secret().unwrap(), secret().unwrap());
        assert_eq!(one.len(), 32);
        assert_ne!(one, two);
    }
}
