//! The system calls the standard library doesn't offer, each wrapped so that the rest of the crate needs no `unsafe`.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::Duration;

pub const READABLE: i16 = libc::POLLIN;
pub const WRITABLE: i16 = libc::POLLOUT;

fn checked(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

/// One thing to wait for: `fd` ready for `events`. After [`wait`], `ready` says whether it is, or has ended or failed,
/// which its next read or write tells.
#[derive(Debug, Clone, Copy)]
pub struct Interest {
    pub fd: RawFd,
    pub events: i16,
    pub ready: bool,
}

impl Interest {
    pub fn new(fd: RawFd, events: i16) -> Interest {
        Interest { fd, events, ready: false }
    }
}

/// Waits until one of `interests` is ready, for `within` at most: how many are.
pub fn wait(interests: &mut [Interest], within: Duration) -> io::Result<usize> {
    let mut fds: Vec<libc::pollfd> = interests
        .iter()
        // One that is asked nothing is left out, -1 to poll: it would come back at once for good once its other end closed.
        .map(|interest| libc::pollfd {
            fd: if interest.events == 0 { -1 } else { interest.fd },
            events: interest.events,
            revents: 0,
        })
        .collect();
    // Rounded up, so that the last part of a millisecond isn't a busy loop.
    let millis = i32::try_from(within.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
    let ready = loop {
        // SAFETY: `fds` is an array of its length, which poll reads and writes only during the call.
        match checked(unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) }) {
            Ok(ready) => break ready,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    };
    for (interest, fd) in interests.iter_mut().zip(&fds) {
        interest.ready = fd.revents != 0;
    }
    Ok(ready as usize)
}

fn option(fd: RawFd, level: libc::c_int, name: libc::c_int, value: libc::c_int) -> io::Result<()> {
    // SAFETY: the option's value is the integer `value`, whose address and size are given.
    checked(unsafe {
        libc::setsockopt(fd, level, name, (&raw const value).cast(), size_of::<libc::c_int>() as libc::socklen_t)
    })?;
    Ok(())
}

fn close_on_exec(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl with F_SETFD takes an integer and touches no memory.
    checked(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) })?;
    Ok(())
}

fn socket(family: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: a new socket, which nothing else owns yet.
    let socket = unsafe { OwnedFd::from_raw_fd(checked(libc::socket(family, libc::SOCK_STREAM, 0))?) };
    close_on_exec(socket.as_raw_fd())?;
    Ok(socket)
}

/// Listens on `address`. One for IPv6 takes IPv6 alone: the same port listens for IPv4 on a socket of its own, so that a
/// program sees an IPv4 client's address as it is and not as `::ffff:…`, as with lighttpd's sockets for HTTPS.
pub fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    let (family, raw, size) = match address {
        SocketAddr::V4(v4) => {
            // SAFETY: all zeros are a valid sockaddr_in, and it fits into a sockaddr_storage.
            let mut raw: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            let to = unsafe { &mut *(&raw mut raw).cast::<libc::sockaddr_in>() };
            to.sin_family = libc::AF_INET as libc::sa_family_t;
            to.sin_port = v4.port().to_be();
            to.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
            (libc::AF_INET, raw, size_of::<libc::sockaddr_in>())
        }
        SocketAddr::V6(v6) => {
            // SAFETY: as above, for a sockaddr_in6.
            let mut raw: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            let to = unsafe { &mut *(&raw mut raw).cast::<libc::sockaddr_in6>() };
            to.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            to.sin6_port = v6.port().to_be();
            to.sin6_addr.s6_addr = v6.ip().octets();
            (libc::AF_INET6, raw, size_of::<libc::sockaddr_in6>())
        }
    };
    let socket = socket(family)?;
    // A port whose last connections are still closing can be listened on again: the script starts a server right after it
    // killed one.
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
    if address.is_ipv6() {
        option(socket.as_raw_fd(), libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, 1)?;
    }
    // SAFETY: `raw` holds an address of `size` bytes, of the socket's family.
    checked(unsafe { libc::bind(socket.as_raw_fd(), (&raw const raw).cast(), size as libc::socklen_t) })?;
    // SAFETY: listen touches no memory.
    checked(unsafe { libc::listen(socket.as_raw_fd(), 128) })?;
    let listener = TcpListener::from(socket);
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Connects to the unix socket at `path` without ever waiting: a program whose queue of connections is full gives
/// `WouldBlock`, where the standard library's connect would wait for as long as the program hangs.
pub fn connect_unix(path: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::from(socket(libc::AF_UNIX)?);
    stream.set_nonblocking(true)?;
    // SAFETY: all zeros are a valid sockaddr_un.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the socket's path is too long"));
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    // SAFETY: `address` is a whole sockaddr_un, its path ended by a zero.
    checked(unsafe {
        libc::connect(
            stream.as_raw_fd(),
            (&raw const address).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    })?;
    Ok(stream)
}

/// Lets the kernel find out that the other end of `stream` is gone, within about 2 minutes: a console left open by a
/// computer that lost its network would hold its connection for good.
pub fn keep_alive(stream: &TcpStream) -> io::Result<()> {
    let fd = stream.as_raw_fd();
    option(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1)?;
    #[cfg(target_os = "linux")]
    {
        option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 60)?;
        option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10)?;
        option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 6)?;
    }
    Ok(())
}

/// Makes `command`'s program start with no file of ours but its standard three, whatever another thread had just opened,
/// and with the signals as lighttpd leaves them. A `cgi` program has SIGPIPE and SIGUSR1 ignored, as lighttpd itself has:
/// one whose browser went away goes on to its end, where the default, which the standard library gives a program, would
/// kill it. The FastCGI program has every signal's default.
pub fn prepare(command: &mut Command, cgi: bool) {
    let after_fork = move || {
        for fd in 3..256 {
            // SAFETY: as in close_on_exec; an fd that isn't open is an error and nothing more.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let (ignored, defaults): (&[_], &[_]) = if cgi {
            (&[libc::SIGPIPE, libc::SIGUSR1], &[libc::SIGHUP])
        } else {
            // `detach` has the terminal's ignored, and a program would inherit that.
            (&[], &[libc::SIGPIPE, libc::SIGUSR1, libc::SIGHUP, libc::SIGTTOU, libc::SIGTTIN, libc::SIGTSTP])
        };
        // SAFETY: signal with a standard disposition; it may be called between fork and exec.
        unsafe {
            for signal in ignored {
                libc::signal(*signal, libc::SIG_IGN);
            }
            for signal in defaults {
                libc::signal(*signal, libc::SIG_DFL);
            }
        }
        Ok(())
    };
    // SAFETY: the closure makes only calls that are allowed between fork and exec, and allocates nothing.
    unsafe { command.pre_exec(after_fork) };
}

/// Makes reads and writes of `fd` return at once when there is nothing to do.
pub fn never_wait(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl with F_GETFL and F_SETFL takes integers alone.
    unsafe {
        let flags = checked(libc::fcntl(fd, libc::F_GETFL))?;
        checked(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK))?;
    }
    Ok(())
}

/// Sends `signal` to `pid`, a child of ours that hasn't been waited for, so the number is still its own.
pub fn signal(pid: u32, signal: libc::c_int) -> io::Result<()> {
    // SAFETY: kill touches no memory.
    checked(unsafe { libc::kill(pid as libc::pid_t, signal) })?;
    Ok(())
}

pub enum Forked {
    Parent(libc::pid_t),
    Child,
}

/// Forks. Only while this process has a single thread, before the server's own start: a fork copies the calling thread
/// alone, and a lock another held would stay locked in the child.
pub fn fork() -> io::Result<Forked> {
    // SAFETY: the callers, crate::daemon alone, fork before any thread is made.
    match checked(unsafe { libc::fork() })? {
        0 => Ok(Forked::Child),
        pid => Ok(Forked::Parent(pid)),
    }
}

/// Waits for the child `pid` to end: how, in words.
pub fn wait_for(pid: libc::pid_t) -> io::Result<String> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is written during the call alone.
        match checked(unsafe { libc::waitpid(pid, &raw mut status, 0) }) {
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(ExitStatus::from_raw(status).to_string())
}

/// Leaves the terminal, or the script, that started this process: a session of its own, in `/`, the standard files on
/// /dev/null, and the terminal's signals ignored, as lighttpd's daemonize has it. Its CGI programs inherit all of it.
pub fn detach() -> io::Result<()> {
    // SAFETY: none of these touches memory but the literal paths.
    unsafe {
        checked(libc::setsid())?;
        for terminal in [libc::SIGTTOU, libc::SIGTTIN, libc::SIGTSTP, libc::SIGHUP] {
            libc::signal(terminal, libc::SIG_IGN);
        }
        checked(libc::chdir(c"/".as_ptr()))?;
        let null = checked(libc::open(c"/dev/null".as_ptr(), libc::O_RDWR))?;
        for standard in 0..3 {
            checked(libc::dup2(null, standard))?;
        }
        if null > 2 {
            libc::close(null);
        }
    }
    Ok(())
}

/// Has the kernel kill this process when its parent ends, so that `killall -9 lighttpd` leaves nothing: killed before its
/// parent, a server would be started again by it just before the parent dies too. `parent` may be gone already.
pub fn die_with(parent: u32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl with PR_SET_PDEATHSIG takes integers alone.
    checked(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) })?;
    if std::os::unix::process::parent_id() != parent {
        return Err(io::Error::other("the process that keeps the server is gone"));
    }
    Ok(())
}
