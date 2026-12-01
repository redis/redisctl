use std::ffi::OsString;
use std::io;
#[cfg(target_vendor = "apple")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{Instant, interval, sleep_until, timeout_at};

const CHECK_INTERVAL: Duration = Duration::from_millis(25);

pub(super) fn runner(name: &str) -> io::Result<Command> {
    let path = which::which(name).map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{name} is missing on PATH"),
        )
    })?;
    Ok(Command::new(std::path::absolute(path)?))
}

pub(super) fn password(bytes: Vec<u8>) -> Result<OsString, std::string::FromUtf8Error> {
    Ok(OsString::from_vec(bytes))
}

pub(super) fn run(mut command: Command) -> io::Result<i32> {
    // A terminal already owns the foreground process group. For MCP pipes,
    // supervise a separate group so stopping a wrapper also stops its children.
    let Some(input) = Input::stdin()? else {
        return Err(command.exec());
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(supervise(command, input))
}

enum Input {
    Pipe,
    Socket {
        #[cfg(target_vendor = "apple")]
        events: OwnedFd,
    },
}

impl Input {
    fn stdin() -> io::Result<Option<Self>> {
        let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat initializes the struct on success.
        let kind = unsafe {
            if libc::fstat(libc::STDIN_FILENO, info.as_mut_ptr()) != 0 {
                return Ok(None);
            }
            info.assume_init().st_mode & libc::S_IFMT
        };
        Ok(match kind {
            libc::S_IFIFO => Some(Self::Pipe),
            libc::S_IFSOCK => Some(Self::Socket {
                #[cfg(target_vendor = "apple")]
                events: socket_events()?,
            }),
            _ => None,
        })
    }

    fn closed(&self) -> bool {
        match self {
            Self::Pipe => poll_hangup(libc::POLLHUP),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::Socket {} => poll_hangup(libc::POLLHUP | libc::POLLRDHUP),
            #[cfg(target_vendor = "apple")]
            Self::Socket { events } => socket_eof(events),
            #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
            Self::Socket {} => {
                let mut byte = 0u8;
                // SAFETY: peek at most one byte without consuming the child's input.
                let count = unsafe {
                    libc::recv(
                        libc::STDIN_FILENO,
                        (&raw mut byte).cast(),
                        1,
                        libc::MSG_PEEK | libc::MSG_DONTWAIT,
                    )
                };
                count == 0
            }
        }
    }
}

fn poll_hangup(events: libc::c_short) -> bool {
    let mut poll = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events,
        revents: 0,
    };
    // SAFETY: poll describes one file descriptor and the timeout is zero.
    unsafe { libc::poll(&mut poll, 1, 0) > 0 && poll.revents & events != 0 }
}

#[cfg(target_vendor = "apple")]
fn socket_events() -> io::Result<OwnedFd> {
    // SAFETY: kqueue returns a fresh descriptor on success.
    let events = unsafe {
        let fd = libc::kqueue();
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let change = libc::kevent {
        ident: libc::STDIN_FILENO as libc::uintptr_t,
        filter: libc::EVFILT_READ,
        flags: libc::EV_ADD,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: register one read filter on stdin. No events are read here.
    unsafe {
        let fd = events.as_raw_fd();
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
            || libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(events)
}

#[cfg(target_vendor = "apple")]
fn socket_eof(events: &OwnedFd) -> bool {
    // EV_EOF reports peer write shutdown even with unread data in the socket.
    let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
    let timeout = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: kevent initializes the single event record when it returns 1.
    unsafe {
        libc::kevent(
            events.as_raw_fd(),
            std::ptr::null(),
            0,
            event.as_mut_ptr(),
            1,
            &timeout,
        ) == 1
            && event.assume_init().flags & libc::EV_EOF != 0
    }
}

struct ProcessGroup(i32);

impl ProcessGroup {
    fn signal(&self, signal: i32) -> bool {
        // SAFETY: a negative PID sends the signal to the child's process group.
        unsafe { libc::kill(-self.0, signal) == 0 }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

async fn supervise(mut command: Command, input: Input) -> io::Result<i32> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    command.process_group(0);
    let mut child = tokio::process::Command::from(command).spawn()?;
    let group = ProcessGroup(child.id().expect("new child has a PID") as i32);
    let mut check = interval(CHECK_INTERVAL);

    let (mut status, stop) = loop {
        tokio::select! {
            status = child.wait() => break (Some(status), Some(libc::SIGTERM)),
            _ = terminate.recv() => break (None, Some(libc::SIGTERM)),
            _ = interrupt.recv() => break (None, Some(libc::SIGINT)),
            _ = hangup.recv() => break (None, Some(libc::SIGHUP)),
            _ = check.tick() => if input.closed() { break (None, None); },
        }
    };

    let stop = match stop {
        Some(signal) => signal,
        None => {
            // Let the server observe EOF and finish before signaling the group.
            let deadline = Instant::now() + super::SHUTDOWN_GRACE;
            tokio::select! {
                result = child.wait() => status = Some(result),
                _ = terminate.recv() => {},
                _ = interrupt.recv() => {},
                _ = hangup.recv() => {},
                _ = sleep_until(deadline) => {},
            }
            libc::SIGTERM
        }
    };
    let deadline = Instant::now() + super::SHUTDOWN_GRACE;
    if group.signal(stop) {
        if status.is_none() {
            status = timeout_at(deadline, child.wait()).await.ok();
        }
        // A wrapper may exit before its own children finish shutting down.
        while Instant::now() < deadline && group.signal(0) {
            check.tick().await;
        }
    }
    drop(group);
    match status {
        Some(result) => result.map(exit_code),
        None => child.wait().await.map(exit_code),
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}
