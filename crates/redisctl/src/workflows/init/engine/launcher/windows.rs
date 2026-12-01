use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::null;
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub(super) fn runner(name: &str) -> io::Result<Command> {
    let not_found = || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{name} is missing on PATH"),
        )
    };
    let path = which::which(name).map_err(|_| not_found())?;
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or("");
    if extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("com") {
        // A relative PATH entry must not turn this back into a bare name lookup.
        return Ok(Command::new(std::path::absolute(path)?));
    }
    if name == "npx" && extension.eq_ignore_ascii_case("cmd") {
        // npm's standard shim forwards %* through cmd.exe. Invoke its Node
        // entry point directly so the endpoint never goes through that expansion.
        let dir = path.parent().ok_or_else(not_found)?;
        let entry = dir.join("node_modules/npm/bin/npx-cli.js");
        if !entry.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "npm npx-cli.js is missing next to npx.cmd",
            ));
        }
        let node = dir.join("node.exe");
        let node = if node.is_file() {
            node
        } else {
            which::which(Path::new("node.exe")).map_err(|_| not_found())?
        };
        let mut command = Command::new(node);
        command.arg(entry);
        return Ok(command);
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{name} has an unsupported Windows launcher"),
    ))
}

pub(super) fn password(bytes: Vec<u8>) -> Result<OsString, std::string::FromUtf8Error> {
    String::from_utf8(bytes).map(OsString::from)
}

pub(super) fn run(mut command: Command) -> io::Result<i32> {
    join_kill_on_close_job()?;
    // Relay the client pipe so the launcher can observe EOF. Stdout and stderr
    // are inherited unchanged.
    let stdin = io::stdin();
    // SAFETY: stdin remains open while its handle type is inspected.
    let piped = unsafe { GetFileType(GetStdHandle(STD_INPUT_HANDLE)) } == FILE_TYPE_PIPE;
    if piped {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn()?;
    if let Some(mut input) = child.stdin.take() {
        let (disconnected, monitor) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let _ = io::copy(&mut stdin.lock(), &mut input);
            drop(input);
            let _ = disconnected.send(());
        })?;
        while child.try_wait()?.is_none() {
            if monitor.recv_timeout(Duration::from_millis(25)).is_ok() {
                let deadline = Instant::now() + super::SHUTDOWN_GRACE;
                while Instant::now() < deadline {
                    if let Some(status) = child.try_wait()? {
                        return Ok(status.code().unwrap_or(1));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                return Ok(1);
            }
        }
    }
    Ok(child.wait()?.code().unwrap_or(1))
}

fn join_kill_on_close_job() -> io::Result<()> {
    // SAFETY: null security attributes give a non-inheritable handle. The job
    // receives a correctly sized record, and GetCurrentProcess is a pseudo-handle.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let raw = job.as_raw_handle();
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
            || AssignProcessToJobObject(raw, GetCurrentProcess()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        // Join before spawning to remove the assignment race. Windows closes
        // the sole job handle when this process exits or is forcibly terminated.
        let _ = job.into_raw_handle();
        Ok(())
    }
}
