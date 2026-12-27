//! The system calls that the standard library does not offer. This is the
//! only file in unblame with unsafe code.
//!
//! The functions are declared here by hand, from the C library that the
//! standard library already links. The numbers are the ones of Linux, the
//! same on every processor that Rust supports for Linux.

use std::fs::{self, File};
use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::os::raw::{c_int, c_short, c_ulong};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

/// A new user namespace, from `<sched.h>`.
const CLONE_NEWUSER: c_int = 0x1000_0000;
/// A new network namespace, from `<sched.h>`.
const CLONE_NEWNET: c_int = 0x4000_0000;
/// Reads the flags of a network interface, from `<linux/sockios.h>`.
const SIOCGIFFLAGS: c_ulong = 0x8913;
/// Sets the flags of a network interface, from `<linux/sockios.h>`.
const SIOCSIFFLAGS: c_ulong = 0x8914;
/// The flag that turns an interface on, from `<net/if.h>`.
const IFF_UP: c_short = 0x1;

/// `struct ifreq` from `<net/if.h>`: the name of an interface, then a union
/// that is 24 bytes on 64-bit systems and 16 on 32-bit ones. Only the
/// `ifr_flags` field, a short at the start of the union, is used. The rest
/// is padding, as large as the largest union, so the kernel never reads or
/// writes past the end.
#[repr(C)]
struct InterfaceRequest {
    name: [u8; 16],
    flags: c_short,
    rest: [u8; 22],
}

const _: () = assert!(std::mem::size_of::<InterfaceRequest>() == 40);

// SAFETY: these are the signatures from the Linux man pages, with `uid_t`
// and `gid_t` as u32, which they are on Linux. `geteuid` and `getegid` take
// nothing and cannot fail, so they are safe to call.
unsafe extern "C" {
    fn unshare(flags: c_int) -> c_int;
    fn setns(fd: c_int, nstype: c_int) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    safe fn geteuid() -> u32;
    safe fn getegid() -> u32;
}

/// Moves this process into a new user namespace and a new network namespace,
/// and turns on the loopback interface there. The process keeps its user
/// and group ids, and has no network but `127.0.0.1` and `::1` afterwards.
///
/// Call it before the process starts a second thread: Linux refuses a new
/// user namespace to a process with more than one, with an error.
pub fn enter_new() -> io::Result<()> {
    let (user, group) = (geteuid(), getegid());
    // SAFETY: unshare takes only flags, no pointers, and changes nothing but
    // the namespaces of this process. If it fails, nothing has changed.
    if unsafe { unshare(CLONE_NEWUSER | CLONE_NEWNET) } != 0 {
        return Err(failed("make a user and network namespace"));
    }
    // Map the ids to themselves, so files keep their owner. A normal user
    // may map only its own ids, and must give up setgroups first.
    let write = |path: &str, text: String| {
        fs::write(path, &text).map_err(|error| {
            io::Error::new(error.kind(), format!("could not write {path}: {error}"))
        })
    };
    write("/proc/self/setgroups", "deny".to_owned())?;
    write("/proc/self/uid_map", format!("{user} {user} 1"))?;
    write("/proc/self/gid_map", format!("{group} {group} 1"))?;
    loopback_up()
}

/// Turns on the loopback interface `lo` of this network namespace. A new
/// namespace has it, but turned off.
fn loopback_up() -> io::Result<()> {
    // Any socket will do: the calls only name the interface.
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    let mut request = InterfaceRequest {
        name: [0; 16],
        flags: 0,
        rest: [0; 22],
    };
    request.name[..2].copy_from_slice(b"lo");
    // SAFETY: SIOCGIFFLAGS reads the name from the request and writes the
    // flags into it. The request is a valid `struct ifreq` that lives until
    // the call returns, and the socket is open.
    if unsafe { ioctl(socket.as_raw_fd(), SIOCGIFFLAGS, &raw mut request) } != 0 {
        return Err(failed("read the flags of the loopback interface"));
    }
    request.flags |= IFF_UP;
    // SAFETY: as above. SIOCSIFFLAGS only reads the request.
    if unsafe { ioctl(socket.as_raw_fd(), SIOCSIFFLAGS, &raw const request) } != 0 {
        return Err(failed("turn on the loopback interface"));
    }
    Ok(())
}

/// Starts `command` with its program in the namespaces that `user` and
/// `net` are open on, files from `/proc/<pid>/ns/`. The program gets no
/// extra rights: the rights that joining a user namespace gives are dropped
/// when the program starts, because its user id is not 0.
///
/// The command is taken, so that it cannot be started again after the
/// files are closed.
pub fn spawn_in(mut command: Command, user: &File, net: &File) -> io::Result<Child> {
    let (user, net) = (user.as_raw_fd(), net.as_raw_fd());
    let join = move || {
        // SAFETY: setns takes a file descriptor and flags, no pointers. The
        // descriptors are open, because the files are borrowed until
        // `spawn` below has returned, and the command cannot be started
        // again. A wrong descriptor would only make setns fail.
        if unsafe { setns(user, CLONE_NEWUSER) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        if unsafe { setns(net, CLONE_NEWNET) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    // SAFETY: the closure runs in the new process, after fork and before
    // exec, where only async-signal-safe calls are allowed. It makes two
    // system calls and reads errno. It does not allocate, take a lock or
    // touch memory that other threads change. The new process has one
    // thread, which setns needs for a user namespace.
    unsafe { command.pre_exec(join) };
    command.spawn()
}

/// The error of the last system call, with what unblame tried to do.
fn failed(what: &str) -> io::Error {
    let error = io::Error::last_os_error();
    io::Error::new(error.kind(), format!("could not {what}: {error}"))
}
