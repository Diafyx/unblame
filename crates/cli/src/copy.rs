//! Starts a copy of the whole system: every service in the config file, each
//! as its own process, with a folder of its own. The services of a copy that
//! [`Copy::start`] makes share a network namespace of their own, so they
//! reach each other and nothing else.

use crate::check::CONFIG_HELP;
use crate::config::{self, Address, Config, Service};
use crate::guard::{self, Guard};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, ChildStdin, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use unblame_netns::{Forward, Namespace};

/// The hidden command that runs the holder of a copy's network namespace. It
/// is not in the help text.
pub const NETWORK_COMMAND: &str = "internal-network";

/// How many lines of a service's output are kept, for error messages.
const KEPT_LINES: usize = 20;

/// Longer lines are cut to this many bytes.
const MAX_LINE: usize = 400;

/// Which command each service starts with.
pub type Pick = fn(&Service) -> &config::Command;

/// Every service on its new version.
pub fn new_versions(service: &Service) -> &config::Command {
    &service.new
}

/// Every service that has an old version on it, the others on their new.
pub fn old_versions(service: &Service) -> &config::Command {
    service.old.as_ref().unwrap_or(&service.new)
}

/// A running copy. Its services are stopped, and its folder is removed, when
/// it is dropped.
pub struct Copy<'a> {
    guard: &'a Guard,
    running: Vec<Running>,
    folder: Folder<'a>,
    /// For each service, an address outside the namespace that leads to it.
    forwards: Vec<Forward>,
    /// The copy's own network. None for a copy on the network of this
    /// machine, which only recording uses.
    namespace: Option<Namespace>,
}

/// One running service.
struct Running {
    name: String,
    process: Child,
    /// Held open, because some services stop when their standard input
    /// closes. Closed first when the service is stopped.
    input: Option<ChildStdin>,
    output: Output,
}

/// Why a service did not start.
#[derive(Debug)]
pub struct StartError {
    pub service: String,
    pub problem: Problem,
    /// The last lines the service printed.
    pub output: Vec<String>,
}

#[derive(Debug)]
pub enum Problem {
    /// The system did not allow a network namespace for the copy. No
    /// service has started.
    Network(io::Error),
    /// No address outside the namespace could be made for the service.
    Forward(io::Error),
    /// The temporary folder could not be made or filled.
    Folder(io::Error),
    /// The program on a line of the config file could not be run.
    Run(PathBuf, usize, io::Error),
    /// The guard could not be told about the service.
    Guard(io::Error),
    /// The service ended before it was ready.
    Stopped(ExitStatus),
    /// The service did not accept connections in time.
    NotReady(Option<SocketAddr>, Duration),
    /// The first line of output was not an address on this machine.
    NotAnAddress(String),
    /// The recorder in front of the service could not start.
    Recorder(io::Error),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.service;
        match &self.problem {
            Problem::Network(error) => {
                // About the copy, not about one service, which has not started.
                return write!(
                    f,
                    "could not give the copy a network namespace of its own: {error}.\n\
                     unblame runs every copy of your services in one, so that no service can reach another machine. \
                     It needs no root rights, but some systems do not allow it. \
                     To check, run `unshare --user --net true` without sudo: it must work. \
                     See {CONFIG_HELP}#no-calls-to-other-machines"
                );
            }
            Problem::Forward(error) => write!(
                f,
                "could not make an address outside the copy for `{name}`: {error}"
            ),
            Problem::Folder(error) => {
                write!(f, "could not make the folder of `{name}`: {error}")
            }
            Problem::Run(program, line, error) => write!(
                f,
                "could not run `{}` for `{name}`, from line {line} of the config file: {error}. A program name without a / is looked for on the PATH. A path like ./{name} is taken from the folder of the config file.",
                program.display()
            ),
            Problem::Guard(error) => write!(
                f,
                "could not tell the guard about `{name}`, so it was stopped: {error}"
            ),
            Problem::Stopped(status) => {
                write!(f, "`{name}` stopped before it was ready ({status}).")
            }
            Problem::NotReady(Some(address), wait) => write!(
                f,
                "`{name}` did not accept connections on {address} within {}. Check that it listens on that address, or raise `wait` in the config file.",
                seconds(*wait)
            ),
            Problem::NotReady(None, wait) => write!(
                f,
                "`{name}` did not print its address within {}. With `address = printed`, the first line it prints must be its address, like 127.0.0.1:4000.",
                seconds(*wait)
            ),
            Problem::NotAnAddress(line) => write!(
                f,
                "`{name}` printed `{line}` as its first line, which is not an address on this machine like 127.0.0.1:4000. With `address = printed`, the first line must be the address."
            ),
            Problem::Recorder(error) => write!(
                f,
                "could not start the recorder in front of `{name}`: {error}"
            ),
        }?;
        f.write_str(&show_output(&self.output))
    }
}

/// The last lines a service printed, for an error message.
pub fn show_output(lines: &[String]) -> String {
    if lines.is_empty() {
        return "\nIt printed nothing.".to_owned();
    }
    let mut text = "\nThe last lines it printed:".to_owned();
    for line in lines {
        text.push_str("\n  | ");
        text.push_str(line);
    }
    text
}

fn seconds(wait: Duration) -> String {
    match wait.as_secs() {
        1 => "1 second".to_owned(),
        n => format!("{n} seconds"),
    }
}

impl<'a> Copy<'a> {
    /// Starts every service, each after the services it calls, and waits
    /// until each one accepts connections. `pick` chooses its command.
    /// `on_ready` gets the name of each service as soon as it is ready, the
    /// address on this machine that leads to it, and how long it took.
    ///
    /// All services run in a new network namespace, so that they cannot
    /// reach other machines. They get the addresses inside it in their
    /// commands.
    ///
    /// If one fails, the ones already running are stopped again.
    pub fn start(
        config: &Config,
        pick: impl Fn(&Service) -> &config::Command,
        guard: &'a Guard,
        on_ready: &mut dyn FnMut(&str, SocketAddr, Duration),
    ) -> Result<Self, StartError> {
        Self::launch(
            config,
            &pick,
            guard,
            on_ready,
            &mut |_, address| Ok(address),
            true,
        )
    }

    /// Like [`Copy::start`], but puts something in front of every service
    /// once it is ready, such as a recorder. `front` gets the name and the
    /// address of the service, and returns the address to use instead. The
    /// services started after it get that address in their commands.
    ///
    /// The services run on the network of this machine, as they really run,
    /// because the recorders in front of them run in unblame.
    pub fn start_behind(
        config: &Config,
        pick: impl Fn(&Service) -> &config::Command,
        guard: &'a Guard,
        on_ready: &mut dyn FnMut(&str, SocketAddr, Duration),
        front: &mut dyn FnMut(&str, SocketAddr) -> io::Result<SocketAddr>,
    ) -> Result<Self, StartError> {
        Self::launch(config, &pick, guard, on_ready, front, false)
    }

    fn launch(
        config: &Config,
        pick: &dyn Fn(&Service) -> &config::Command,
        guard: &'a Guard,
        on_ready: &mut dyn FnMut(&str, SocketAddr, Duration),
        front: &mut dyn FnMut(&str, SocketAddr) -> io::Result<SocketAddr>,
        own_network: bool,
    ) -> Result<Self, StartError> {
        let error = |problem| StartError {
            service: config.services[0].name.clone(),
            problem,
            output: Vec::new(),
        };
        // First, so that no service starts if the system does not allow it.
        let namespace = if own_network {
            let namespace = std::env::current_exe().and_then(|program| {
                let mut holder = process::Command::new(program);
                holder.arg(NETWORK_COMMAND);
                Namespace::start(holder)
            });
            Some(namespace.map_err(|problem| error(Problem::Network(problem)))?)
        } else {
            None
        };
        let folder = Folder::new(guard).map_err(|problem| error(Problem::Folder(problem)))?;
        let mut copy = Self {
            guard,
            running: Vec::new(),
            folder,
            forwards: Vec::new(),
            namespace,
        };
        let mut addresses = BTreeMap::new();
        let mut ports = BTreeSet::new();
        for service in &config.services {
            let started = Instant::now();
            let result = copy
                .start_one(config, service, pick, &addresses, &mut ports)
                .and_then(|(inside, outside)| {
                    on_ready(&service.name, outside, started.elapsed());
                    front(&service.name, inside).map_err(Problem::Recorder)
                });
            match result {
                Ok(address) => {
                    addresses.insert(service.name.clone(), address);
                }
                Err(problem) => {
                    let output = copy
                        .running
                        .last()
                        .filter(|running| running.name == service.name)
                        .map(|running| running.output.clone());
                    // Stops everything, so the output is complete.
                    drop(copy);
                    return Err(StartError {
                        service: service.name.clone(),
                        problem,
                        output: output.map_or_else(Vec::new, |output| output.lines()),
                    });
                }
            }
        }
        Ok(copy)
    }

    /// Starts one service and waits until it is ready. Returns the address it
    /// listens on, and the address on this machine that leads to it. Without
    /// a namespace of its own, the two are the same.
    fn start_one(
        &mut self,
        config: &Config,
        service: &Service,
        pick: &dyn Fn(&Service) -> &config::Command,
        addresses: &BTreeMap<String, SocketAddr>,
        ports: &mut BTreeSet<u16>,
    ) -> Result<(SocketAddr, SocketAddr), Problem> {
        let dir = self.folder.path.join(&service.name);
        fs::create_dir(&dir).map_err(Problem::Folder)?;
        if let Some(files) = &service.files {
            copy_folder(files, &dir).map_err(Problem::Folder)?;
        }
        let port = match service.address {
            Address::Given => Some(free_port(ports).map_err(Problem::Folder)?),
            Address::Printed => None,
        };
        let values = config::Values {
            port,
            dir: &dir,
            here: &config.here,
            addresses,
        };
        let command = pick(service);
        let (program, args) = command.expand(&values);
        let mut start = process::Command::new(&program);
        start
            .args(args)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut process = match &self.namespace {
            Some(namespace) => namespace.spawn(start),
            None => start.spawn(),
        }
        .map_err(|error| Problem::Run(program, command.line, error))?;
        let input = process.stdin.take();
        let (output, first_line) = Output::capture(&mut process);
        self.running.push(Running {
            name: service.name.clone(),
            process,
            input,
            output,
        });
        let running = self.running.last_mut().expect("just pushed");
        self.guard
            .watch(running.process.id())
            .map_err(Problem::Guard)?;
        let given = port.map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        let namespace = self.namespace.as_ref();
        let inside = wait_until_ready(running, namespace, given, &first_line, config.wait)?;
        let Some(namespace) = namespace else {
            return Ok((inside, inside));
        };
        let forward = namespace.forward(inside).map_err(Problem::Forward)?;
        let outside = forward.address();
        self.forwards.push(forward);
        Ok((inside, outside))
    }

    /// Stops every service. Returns the services that had already ended by
    /// themselves, with how they ended and their last output.
    pub fn stop(&mut self) -> Vec<(String, ExitStatus, Vec<String>)> {
        let mut ended = Vec::new();
        for running in &mut self.running {
            if let Ok(Some(status)) = running.process.try_wait() {
                ended.push((running.name.clone(), status, running.output.clone()));
            }
        }
        // Closed first, because some services stop when their input closes.
        for running in &mut self.running {
            drop(running.input.take());
        }
        for running in &self.running {
            guard::signal(running.process.id(), "TERM");
        }
        let deadline = Instant::now() + guard::STOP_WAIT;
        while Instant::now() < deadline
            && self
                .running
                .iter_mut()
                .any(|running| matches!(running.process.try_wait(), Ok(None)))
        {
            thread::sleep(Duration::from_millis(20));
        }
        for mut running in self.running.drain(..).rev() {
            // Also reaches programs the service started, if it has ended.
            guard::signal(running.process.id(), "KILL");
            let _ = running.process.kill();
            let _ = running.process.wait();
            self.guard.forget(running.process.id());
        }
        ended
            .into_iter()
            .map(|(name, status, output)| (name, status, output.lines()))
            .collect()
    }
}

impl Drop for Copy<'_> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Waits until the service accepts connections, in the namespace if there is
/// one.
fn wait_until_ready(
    running: &mut Running,
    namespace: Option<&Namespace>,
    given: Option<SocketAddr>,
    first_line: &Receiver<String>,
    wait: Duration,
) -> Result<SocketAddr, Problem> {
    let started = Instant::now();
    let mut address = given;
    loop {
        if let Ok(Some(status)) = running.process.try_wait() {
            return Err(Problem::Stopped(status));
        }
        if address.is_none() {
            match first_line.try_recv() {
                Ok(line) => address = Some(local_address(&line)?),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
            }
        }
        if let Some(address) = address
            && accepts(namespace, address)
        {
            return Ok(address);
        }
        if started.elapsed() >= wait {
            return Err(Problem::NotReady(address, wait));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Whether something accepts connections at the address, in the namespace
/// if there is one. Its holder makes the connection inside, and does not
/// count a connection to itself either.
fn accepts(namespace: Option<&Namespace>, address: SocketAddr) -> bool {
    if let Some(namespace) = namespace {
        return namespace.connect(address).is_ok();
    }
    // If nothing listens on a port, a connection to it can now and then
    // connect to itself: the system picks that same port for our end. That
    // is not a service, so it does not count.
    TcpStream::connect_timeout(&address, Duration::from_millis(200))
        .is_ok_and(|stream| stream.local_addr().ok() != Some(address))
}

/// Reads an address that a service printed. It must be on this machine, so
/// that a copy never sends anything to another one. An address for all
/// interfaces, like 0.0.0.0:4000, means this machine too.
fn local_address(line: &str) -> Result<SocketAddr, Problem> {
    let not_local = || Problem::NotAnAddress(line.to_owned());
    let mut address: SocketAddr = line.trim().parse().map_err(|_| not_local())?;
    if address.ip().is_unspecified() {
        let ip = match address.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        };
        address.set_ip(ip);
    }
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(not_local());
    }
    Ok(address)
}

/// The lowest port unblame gives to a service. Many programs use the ports
/// below it.
const LOWEST_PORT: u16 = 10_000;

/// Finds a free port for a service. The port is free now, but another
/// program could take it before the service does. `used` keeps two services
/// of one copy from getting the same port.
///
/// The port is not one that the system gives to outgoing connections. So a
/// call from one service to another can never take it, and a check that
/// connects to it cannot connect to itself.
fn free_port(used: &mut BTreeSet<u16>) -> io::Result<u16> {
    let outgoing = outgoing_ports_start();
    if outgoing <= LOWEST_PORT + 1000 {
        // An unusual system. Let it pick from its own range.
        for _ in 0..100 {
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
                .local_addr()?
                .port();
            if used.insert(port) {
                return Ok(port);
            }
        }
    } else {
        let range = u64::from(outgoing - LOWEST_PORT);
        for _ in 0..1000 {
            let offset = u16::try_from(random() % range).expect("less than a port");
            let port = LOWEST_PORT + offset;
            if !used.contains(&port) && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
                used.insert(port);
                return Ok(port);
            }
        }
    }
    Err(io::Error::other("found no free port"))
}

/// The first port that the system gives to outgoing connections.
fn outgoing_ports_start() -> u16 {
    fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|text| text.split_whitespace().next()?.parse().ok())
        .unwrap_or(32_768)
}

/// A random number. The standard library makes a new random key for every
/// hasher, which is enough to spread ports.
fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

/// Copies the files and folders in `from` into `to`. Links and other special
/// files are an error, so that nothing outside `from` is copied.
fn copy_folder(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            fs::create_dir(&target)?;
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        } else {
            return Err(io::Error::other(format!(
                "{} is a link or a special file, which unblame does not copy",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// The temporary folder of one copy. Every service gets a folder in it.
struct Folder<'a> {
    path: PathBuf,
    guard: &'a Guard,
}

impl<'a> Folder<'a> {
    fn new(guard: &'a Guard) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let name = format!(
                "{}{}-{}",
                guard::FOLDER_PREFIX,
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            match fs::create_dir(&path) {
                Ok(()) => {
                    let folder = Self { path, guard };
                    guard.watch_folder(&folder.path)?;
                    return Ok(folder);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Folder<'_> {
    fn drop(&mut self) {
        // If this fails, the folder stays in the temporary folder.
        let _ = fs::remove_dir_all(&self.path);
        self.guard.forget_folder(&self.path);
    }
}

/// The last lines a service printed, on standard output and standard error
/// together.
#[derive(Clone)]
struct Output {
    lines: Arc<Mutex<VecDeque<String>>>,
    /// How many of the two streams have ended.
    ended: Arc<(Mutex<u8>, Condvar)>,
}

impl Output {
    /// Reads both streams of the service in threads of their own. The
    /// receiver gets the first line of standard output.
    fn capture(process: &mut Child) -> (Self, Receiver<String>) {
        let output = Self {
            lines: Arc::default(),
            ended: Arc::default(),
        };
        let (first_line, receiver) = mpsc::channel();
        if let Some(stdout) = process.stdout.take() {
            let mut first_line = Some(first_line);
            output.read(stdout, move |line| {
                if let Some(sender) = first_line.take() {
                    let _ = sender.send(line.to_owned());
                }
            });
        } else {
            output.end();
        }
        if let Some(stderr) = process.stderr.take() {
            output.read(stderr, |_| {});
        } else {
            output.end();
        }
        (output, receiver)
    }

    fn read(
        &self,
        stream: impl Read + Send + 'static,
        mut each: impl FnMut(&str) + Send + 'static,
    ) {
        let output = self.clone();
        thread::spawn(move || {
            read_lines(stream, |line| {
                each(&line);
                let mut lines = output.lines.lock().unwrap_or_else(PoisonError::into_inner);
                if lines.len() == KEPT_LINES {
                    lines.pop_front();
                }
                lines.push_back(line);
            });
            output.end();
        });
    }

    fn end(&self) {
        let (ended, changed) = &*self.ended;
        *ended.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        changed.notify_all();
    }

    /// The kept lines. Waits a moment for both streams to end, so that the
    /// last lines are there.
    fn lines(&self) -> Vec<String> {
        let (ended, changed) = &*self.ended;
        let ended = ended.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = changed
            .wait_timeout_while(ended, Duration::from_secs(1), |ended| *ended < 2)
            .unwrap_or_else(PoisonError::into_inner);
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().cloned().collect()
    }
}

/// Calls `each` for every line, without its line end. Long lines are cut,
/// so that a service cannot fill the memory with one line.
fn read_lines(stream: impl Read, mut each: impl FnMut(String)) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        let buffer = match reader.fill_buf() {
            Ok([]) => break,
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (used, complete) = match buffer.iter().position(|&byte| byte == b'\n') {
            Some(end) => (end + 1, true),
            None => (buffer.len(), false),
        };
        let room = MAX_LINE.saturating_sub(line.len());
        line.extend_from_slice(&buffer[..used.min(room)]);
        reader.consume(used);
        if complete {
            each(finish(&mut line));
        }
    }
    if !line.is_empty() {
        each(finish(&mut line));
    }
}

fn finish(line: &mut Vec<u8>) -> String {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches(['\n', '\r']).to_owned();
    line.clear();
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printed_addresses_must_be_on_this_machine() {
        assert_eq!(
            local_address("127.0.0.1:4000").unwrap(),
            "127.0.0.1:4000".parse().unwrap()
        );
        assert_eq!(
            local_address(" [::1]:4000 ").unwrap(),
            "[::1]:4000".parse().unwrap()
        );
        assert_eq!(
            local_address("0.0.0.0:4000").unwrap(),
            "127.0.0.1:4000".parse().unwrap()
        );
        assert_eq!(
            local_address("[::]:4000").unwrap(),
            "[::1]:4000".parse().unwrap()
        );
        for wrong in [
            "10.0.0.5:4000",
            "127.0.0.1:0",
            "localhost:4000",
            "4000",
            "listening on 127.0.0.1:4000",
            "",
        ] {
            assert!(local_address(wrong).is_err(), "accepted {wrong:?}");
        }
    }

    #[test]
    fn reads_lines_and_cuts_long_ones() {
        let mut long = vec![b'x'; MAX_LINE * 3];
        long.extend_from_slice(b"\r\nlast");
        let text = [b"one\n\n".as_slice(), b"t\xffo\n", &long].concat();
        let mut lines = Vec::new();
        read_lines(text.as_slice(), |line| lines.push(line));
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "one");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "t\u{fffd}o");
        assert_eq!(lines[3], "x".repeat(MAX_LINE));
        assert_eq!(lines[4], "last");
    }

    #[test]
    fn free_ports_are_not_given_twice() {
        let mut used = BTreeSet::new();
        for _ in 0..200 {
            free_port(&mut used).unwrap();
        }
        assert_eq!(used.len(), 200);
        let outgoing = outgoing_ports_start();
        assert!(
            outgoing > 20_000,
            "this test needs the usual range, not {outgoing}"
        );
        assert!(
            used.iter()
                .all(|port| (LOWEST_PORT..outgoing).contains(port)),
            "{used:?}"
        );
    }

    #[test]
    fn copies_a_folder_with_its_subfolders() {
        let base = std::env::temp_dir().join(format!("unblame-cli-unit-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        let (from, to) = (base.join("from"), base.join("to"));
        fs::create_dir_all(from.join("a/b")).unwrap();
        fs::write(from.join("top.txt"), "1").unwrap();
        fs::write(from.join("a/b/deep.txt"), "2").unwrap();
        fs::create_dir(&to).unwrap();
        copy_folder(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("top.txt")).unwrap(), "1");
        assert_eq!(fs::read_to_string(to.join("a/b/deep.txt")).unwrap(), "2");

        std::os::unix::fs::symlink("/", from.join("link")).unwrap();
        let again = base.join("again");
        fs::create_dir(&again).unwrap();
        let error = copy_folder(&from, &again).unwrap_err();
        assert!(error.to_string().contains("is a link"), "{error}");
        fs::remove_dir_all(&base).unwrap();
    }
}
