use anyhow::{Context, Result, ensure};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI32, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(10);
const GRACE: Duration = Duration::from_millis(250);

pub struct Captured {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: ExitStatus,
    pub interrupted: bool,
    pub timed_out: bool,
    pub capped: bool,
    /// A pipe stayed open after the command exited, or a pipe read failed.
    pub drain_incomplete: bool,
    /// What the limit left out of each stream, when it did.
    pub stdout_gap: Option<Gap>,
    pub stderr_gap: Option<Gap>,
}

/// How the line that stands for a gap ends.
const LEFT_OUT: &str =
    " left out here: a capture keeps the first and the last 16 MiB of a stream ...]";

/// The middle of a stream that printed more than the limit: its first and its
/// last bytes are kept, since what a command ends with is what became of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    /// Where the bytes were left out: the kept bytes before them.
    pub at: usize,
    pub bytes: u64,
    /// Line ends among them: whole lines, unless the lines are too long.
    pub lines: u64,
}

impl Gap {
    /// Whether `line` is the one `mark` writes.
    pub fn is_mark(line: &str) -> bool {
        line.starts_with("[... ") && line.ends_with(LEFT_OUT)
    }
    fn size(&self) -> String {
        format!("{} lines ({} bytes)", self.lines, self.bytes)
    }
    /// What was left out of `saved` and after which of its lines, in words.
    pub fn describe(&self, saved: &[u8]) -> String {
        let line = memchr::memchr_iter(b'\n', &saved[..self.at]).count();
        format!("{} left out after line {line}", self.size())
    }
    /// `saved` with a line that says what is missing, where it is missing.
    pub fn mark(&self, mut saved: Vec<u8>) -> Vec<u8> {
        let start = if self.at == 0 || saved[self.at - 1] == b'\n' {
            ""
        } else {
            "\n"
        };
        let line = format!("{start}[... {}{LEFT_OUT}\n", self.size());
        saved.splice(self.at..self.at, line.into_bytes());
        saved
    }
}

#[cfg(unix)]
struct Drained {
    saved: Vec<u8>,
    gap: Option<Gap>,
    incomplete: bool,
}

/// At most `limit` bytes of a stream: its first half, then a ring over the
/// second half that keeps the latest bytes.
#[cfg(unix)]
struct Kept {
    saved: Vec<u8>,
    limit: usize,
    /// The oldest byte of the ring, once the stream passed the limit.
    oldest: usize,
    bytes: u64,
    lines: u64,
    /// The last byte left out ended a line: the oldest one starts the next.
    line_starts: bool,
}

#[cfg(unix)]
impl Kept {
    fn new(limit: usize) -> Self {
        Self {
            saved: Vec::new(),
            limit,
            oldest: limit / 2,
            bytes: 0,
            lines: 0,
            line_starts: false,
        }
    }
    fn push(&mut self, mut read: &[u8]) {
        let (fits, rest) = read.split_at(read.len().min(self.limit - self.saved.len()));
        self.saved.extend_from_slice(fits);
        read = rest;
        while !read.is_empty() {
            let (next, rest) = read.split_at(read.len().min(self.limit - self.oldest));
            let overwritten = &mut self.saved[self.oldest..self.oldest + next.len()];
            self.bytes += next.len() as u64;
            self.lines += memchr::memchr_iter(b'\n', overwritten).count() as u64;
            self.line_starts = overwritten.ends_with(b"\n");
            overwritten.copy_from_slice(next);
            self.oldest += next.len();
            if self.oldest == self.limit {
                self.oldest = self.limit / 2;
            }
            read = rest;
        }
    }
    /// The bytes in order. What was left out is widened to whole lines when
    /// their ends are near, else to whole characters.
    fn finish(mut self) -> (Vec<u8>, Option<Gap>) {
        if self.bytes == 0 {
            return (self.saved, None);
        }
        let half = self.limit / 2;
        self.saved[half..].rotate_left(self.oldest - half);
        let reach = (self.limit / 8).clamp(1, 65536);
        let (head, tail) = self.saved.split_at(half);
        let near = &head[half.saturating_sub(reach)..];
        let start = match memchr::memrchr(b'\n', near) {
            Some(i) => half - near.len() + i + 1,
            None => half - cut_character(head),
        };
        let end = match memchr::memchr(b'\n', &tail[..tail.len().min(reach)]) {
            _ if self.line_starts => half,
            Some(i) => half + i + 1,
            None => {
                half + tail
                    .iter()
                    .take(3)
                    .take_while(|&&b| b & 0xc0 == 0x80)
                    .count()
            }
        };
        self.bytes += (end - start) as u64;
        self.lines += memchr::memchr_iter(b'\n', &self.saved[start..end]).count() as u64;
        self.saved.drain(start..end);
        let gap = Gap {
            at: start,
            bytes: self.bytes,
            lines: self.lines,
        };
        (self.saved, Some(gap))
    }
}

/// Bytes at the end of `head` that begin a character it does not finish.
#[cfg(unix)]
fn cut_character(head: &[u8]) -> usize {
    for back in 1..=head.len().min(4) {
        let length = match head[head.len() - back] {
            0x80..=0xbf => continue,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xff => 4,
            _ => 1,
        };
        return if length > back { back } else { 0 };
    }
    0
}

/// Wait until the pipe has bytes, or POLL elapses so cancellation stays responsive;
/// whether a read has something to say (its end and an error included).
/// Sleeping instead would cap a stream at one pipe buffer per poll interval.
#[cfg(unix)]
fn readable(fd: std::os::fd::RawFd) -> bool {
    let mut watch = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid descriptor entry, which outlives the call.
    unsafe { libc::poll(&mut watch, 1, POLL.as_millis() as libc::c_int) > 0 }
}

#[cfg(unix)]
fn drain(
    mut reader: impl Read + std::os::fd::AsRawFd,
    limit: usize,
    stop: Arc<AtomicBool>,
) -> Drained {
    let mut kept = Kept::new(limit);
    let mut buf = [0; 8192];
    let incomplete = loop {
        if stop.load(Ordering::SeqCst) {
            break true;
        }
        match reader.read(&mut buf) {
            Ok(0) => break false,
            // Excess bytes are drained too, so a chatty command can still finish.
            Ok(n) => kept.push(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                readable(reader.as_raw_fd());
            }
            Err(_) => break true,
        }
    };
    let (saved, gap) = kept.finish();
    Drained {
        saved,
        gap,
        incomplete,
    }
}

#[cfg(unix)]
fn nonblocking(pipe: &impl std::os::fd::AsRawFd) -> Result<()> {
    let fd = pipe.as_raw_fd();
    // These descriptors are owned child-output pipes; preserve their other flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error()).context("set capture pipe nonblocking");
    }
    Ok(())
}

/// Whether this process is writing its answer, its work done.
static WRITING: AtomicBool = AtomicBool::new(false);
/// The status a signal ends the process with then.
static STATUS: AtomicI32 = AtomicI32::new(130);

/// Run `write`, which writes this process's own output: a termination signal
/// ends the process there (status 130) instead of only being noted, since
/// a write to a pipe nobody reads returns to no one who would look.
pub fn interruptible<R>(write: impl FnOnce() -> R) -> R {
    WRITING.store(true, Ordering::SeqCst);
    let result = write();
    WRITING.store(false, Ordering::SeqCst);
    result
}

/// `interruptible` for what follows a complete answer: a signal ends the
/// process there too, with the status it was about to exit with.
pub fn interruptible_after<R>(status: i32, rest: impl FnOnce() -> R) -> R {
    STATUS.store(status, Ordering::SeqCst);
    interruptible(rest)
}

/// Turn SIGINT, SIGTERM and SIGHUP into `cancel`, replacing whatever the
/// caller left (an ignored SIGHUP under `nohup`, say), so a wrapped command is
/// stopped and its status reported (130) instead of this process dying first.
/// An ignored SIGCHLD goes back to its default: under it a finished child
/// leaves no status, and its output would be lost with it.
///
/// A direct `sigaction` rather than a signal-handling crate: on Apple
/// platforms that crate links the Foundation framework, whose loading cost
/// most of a millisecond on every invocation, every hook included.
#[cfg(unix)]
pub fn cancel_on_termination(cancel: Arc<AtomicBool>) -> Result<()> {
    static CANCEL: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    extern "C" fn handle(_: libc::c_int) {
        // Atomic accesses and `_exit`: async-signal-safe.
        if WRITING.load(Ordering::SeqCst) {
            // SAFETY: ends the process without running any handler.
            unsafe { libc::_exit(STATUS.load(Ordering::SeqCst)) };
        }
        if let Some(cancel) = CANCEL.get() {
            cancel.store(true, Ordering::SeqCst);
        }
    }
    ensure!(
        CANCEL.set(cancel).is_ok(),
        "termination handler already installed"
    );
    // SAFETY: restores a default disposition; no handler is involved.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: a zeroed sigaction is a valid starting value, and the
        // handler only touches an initialized atomic.
        let installed = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handle as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        if installed != 0 {
            return Err(std::io::Error::last_os_error()).context("install termination handler");
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn cancel_on_termination(cancel: Arc<AtomicBool>) -> Result<()> {
    ctrlc::set_handler(move || cancel.store(true, Ordering::SeqCst))?;
    Ok(())
}

/// Standard input, read until it ends or `cancel` is set. What it still sends
/// within a grace period of the signal is read too: Ctrl-C reaches a whole
/// pipeline, whose first command may have a last word.
pub struct Input<'a> {
    #[cfg(unix)]
    input: std::fs::File,
    #[cfg(not(unix))]
    input: std::io::Stdin,
    buffer: Vec<u8>,
    #[cfg_attr(not(unix), allow(dead_code))]
    cancel: &'a AtomicBool,
    #[cfg(unix)]
    cancelled: Option<Instant>,
}

impl<'a> Input<'a> {
    pub fn open(cancel: &'a AtomicBool) -> std::io::Result<Self> {
        // Not through the buffer of `Stdin`, whose content no poll would see.
        #[cfg(unix)]
        let input = {
            use std::os::fd::AsFd;
            std::io::stdin().as_fd().try_clone_to_owned()?.into()
        };
        #[cfg(not(unix))]
        let input = std::io::stdin();
        Ok(Self {
            input,
            buffer: vec![0; 1 << 16],
            cancel,
            #[cfg(unix)]
            cancelled: None,
        })
    }

    /// What one read returns, as soon as there is something; empty at the end.
    pub fn read_some(&mut self) -> std::io::Result<&[u8]> {
        loop {
            #[cfg(unix)]
            {
                use std::os::fd::AsRawFd;
                if self.cancel.load(Ordering::SeqCst)
                    && self.cancelled.get_or_insert_with(Instant::now).elapsed() >= GRACE
                {
                    return Ok(&[]);
                }
                if !readable(self.input.as_raw_fd()) {
                    continue;
                }
            }
            match self.input.read(&mut self.buffer) {
                Ok(n) => return Ok(&self.buffer[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Everything up to the end, or a little more than `limit` bytes: with
    /// what was read before an error.
    pub fn read_past(&mut self, limit: usize) -> (Vec<u8>, std::io::Result<()>) {
        let mut bytes = Vec::new();
        while bytes.len() <= limit {
            match self.read_some() {
                Ok([]) => break,
                Ok(read) => bytes.extend_from_slice(read),
                Err(error) => return (bytes, Err(error)),
            }
        }
        (bytes, Ok(()))
    }
}

/// Bound the writing of what a termination signal left to write: a second from
/// the first call, the process ends with status 130 whether or not its reader
/// took it all, since no second signal may come.
pub fn end_soon() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            // Not `exit`: it would wait for the lock of the blocked output.
            #[cfg(unix)]
            // SAFETY: ends the process without running any handler.
            unsafe {
                libc::_exit(130)
            };
            #[cfg(not(unix))]
            std::process::exit(130);
        });
    });
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: i32) {
    // The child starts a dedicated group; this never targets the caller's group.
    unsafe { libc::kill(-(pid as i32), signal) };
}

/// Pipes for both outputs, a closed stdin and a process group of its own.
#[cfg(unix)]
fn prepare(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
}

/// Stops a command whose Scopelet was killed. A host aborts a command by
/// killing its process group, and the command has a group of its own: a
/// SIGKILL, which nothing can catch, would end Scopelet and leave the command
/// running. A small process outside of both groups waits on a pipe only this
/// one holds: it reads a byte when the capture is over, and the end of the pipe
/// when this process died before that.
#[cfg(unix)]
struct Guard {
    pipe: std::io::PipeWriter,
    pid: libc::pid_t,
}

#[cfg(unix)]
impl Guard {
    /// Best effort: without one, only a SIGKILL of this process is missed.
    fn new(group: u32) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let (reader, pipe) = std::io::pipe().ok()?;
        let (end, writer) = (reader.as_raw_fd(), pipe.as_raw_fd());
        // SAFETY: the child calls only async-signal-safe functions, on its own
        // descriptors and stack, and leaves with `_exit`.
        match unsafe { libc::fork() } {
            -1 => None,
            0 => unsafe { Self::watch(end, writer, group as libc::pid_t) },
            pid => Some(Self { pipe, pid }),
        }
    }

    /// # Safety
    /// Only in the child of a `fork`: it closes every other descriptor (the
    /// host waits for the end of those it gave this process) and never returns.
    unsafe fn watch(end: libc::c_int, writer: libc::c_int, group: libc::pid_t) -> ! {
        unsafe {
            libc::setsid();
            // Wherever it is: with its own copy open, the pipe never ends.
            libc::close(writer);
            for fd in (0..libc::getdtablesize().min(4096)).filter(|&fd| fd != end) {
                libc::close(fd);
            }
            let mut byte = 0u8;
            loop {
                match libc::read(end, (&raw mut byte).cast(), 1) {
                    0 => {
                        libc::kill(-group, libc::SIGKILL);
                        break;
                    }
                    -1 if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) => {}
                    _ => break,
                }
            }
            libc::_exit(0)
        }
    }
}

#[cfg(unix)]
impl Drop for Guard {
    fn drop(&mut self) {
        use std::io::Write;
        let _ = self.pipe.write_all(b"\n");
        // SAFETY: reaps the child this guard started, once.
        while unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), 0) } < 0
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {}
    }
}

/// Start `command`. A script without a `#!` line is run by `/bin/sh`, as
/// `execvp` and every shell do: Linux refuses to execute it by itself, and a
/// command that works in a terminal must not fail for being wrapped.
#[cfg(unix)]
fn spawn(command: &mut Command) -> std::io::Result<Child> {
    let refused = match prepare(command).spawn() {
        Err(error) if error.raw_os_error() == Some(libc::ENOEXEC) => error,
        started => return started,
    };
    match by_shell(command) {
        Some(mut shell) => prepare(&mut shell).spawn(),
        None => Err(refused),
    }
}

/// `command` as `/bin/sh` runs it, when it names a script.
#[cfg(unix)]
fn by_shell(command: &Command) -> Option<Command> {
    let script = script(command)?;
    let mut shell = Command::new("/bin/sh");
    shell.arg(script).args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    if let Some(directory) = command.get_current_dir() {
        shell.current_dir(directory);
    }
    Some(shell)
}

/// The file `command` names, looked up on the PATH as it is to start it;
/// None when it is not text. A NUL byte in its first line is how shells tell a
/// program for another machine from a script.
#[cfg(unix)]
fn script(command: &Command) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let program = Path::new(command.get_program());
    let here = command.get_current_dir().unwrap_or(Path::new(""));
    let path = if program.as_os_str().as_encoded_bytes().contains(&b'/') {
        program.to_owned()
    } else {
        let own = command.get_envs().find(|(name, _)| *name == "PATH");
        let path = match own {
            Some((_, value)) => value.map(ToOwned::to_owned),
            None => std::env::var_os("PATH"),
        }?;
        std::env::split_paths(&path)
            .map(|folder| Path::new(".").join(folder).join(program))
            .find(|file| {
                std::fs::metadata(here.join(file))
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })?
    };
    let mut start = Vec::new();
    std::fs::File::open(here.join(&path))
        .ok()?
        .take(256)
        .read_to_end(&mut start)
        .ok()?;
    let line = start.split(|&b| b == b'\n').next().unwrap_or_default();
    (!line.contains(&0)).then_some(path)
}

/// Capture at most `limit` bytes per stream, the first and the last of one
/// that prints more. The child receives closed stdin.
///
/// Supported targets are Unix: nonblocking pipes allow bounded cleanup even if
/// a detached descendant inherits them. Descendants should not outlive commands
/// wrapped by this API; lingering same-group descendants are terminated.
#[cfg(unix)]
pub fn capture(
    command: &mut Command,
    timeout: Duration,
    limit: usize,
    cancel: Arc<AtomicBool>,
) -> Result<Captured> {
    ensure!(limit > 0, "capture limit must be positive");
    // Any command comes through here, a user's own as well as an adapter's:
    // the error names what could not start; callers add their own advice.
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = spawn(command).with_context(|| format!("start {program}"))?;
    let pid = child.id();
    // Before the threads below: a fork copies the calling one only.
    let _guard = Guard::new(pid);
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    if let Err(error) = nonblocking(&stdout).and_then(|()| nonblocking(&stderr)) {
        signal_group(pid, libc::SIGKILL);
        let _ = child.wait();
        return Err(error);
    }
    let stop = Arc::new(AtomicBool::new(false));
    // Each reader says when its stream ends, which is when a command finishes:
    // the loop below wakes for it instead of finding out up to POLL later.
    let (ended_tx, ended_rx) = std::sync::mpsc::channel::<()>();
    let (halt, ended) = (stop.clone(), ended_tx.clone());
    let out = thread::spawn(move || {
        let drained = drain(stdout, limit, halt);
        let _ = ended.send(());
        drained
    });
    let (halt, ended) = (stop.clone(), ended_tx);
    let err = thread::spawn(move || {
        let drained = drain(stderr, limit, halt);
        let _ = ended.send(());
        drained
    });
    // Streams known to have ended, and the wait once both have while the
    // command still runs (it closed its outputs): short, then up to POLL.
    let mut streams_ended = 0;
    let mut idle = Duration::from_millis(1);
    let start = Instant::now();
    let mut interrupted = false;
    let mut timed_out = false;
    let mut status = None;
    let mut exited_at = None;
    let mut shutdown_at = None;
    let mut forced_drain_stop = false;
    loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(done)) => {
                    status = Some(done);
                    exited_at = Some(Instant::now());
                }
                Ok(None) => {}
                Err(error) => {
                    signal_group(pid, libc::SIGKILL);
                    let _ = child.wait();
                    stop.store(true, Ordering::SeqCst);
                    let _ = out.join();
                    let _ = err.join();
                    return Err(error).context("wait for captured command");
                }
            }
        }
        if shutdown_at.is_none() {
            if let Some(exited) = exited_at {
                if streams_ended == 2 || (out.is_finished() && err.is_finished()) {
                    break;
                }
                // Do not turn an already completed command into a timeout because
                // an orphan (possibly in another session) still holds its pipes.
                if exited.elapsed() >= GRACE {
                    forced_drain_stop = true;
                    stop.store(true, Ordering::SeqCst);
                    signal_group(pid, libc::SIGTERM);
                    shutdown_at = Some(Instant::now());
                }
            } else {
                interrupted = cancel.load(Ordering::SeqCst);
                timed_out = !interrupted && start.elapsed() >= timeout;
                if interrupted || timed_out {
                    signal_group(
                        pid,
                        if interrupted {
                            libc::SIGINT
                        } else {
                            libc::SIGTERM
                        },
                    );
                    shutdown_at = Some(Instant::now());
                }
            }
        }
        if shutdown_at.is_some_and(|at| at.elapsed() >= GRACE) {
            signal_group(pid, libc::SIGKILL);
            stop.store(true, Ordering::SeqCst);
            if status.is_some() {
                break;
            }
        }
        // At most POLL, so a timeout or an interruption stays responsive; less
        // when a stream ends, so a command of a millisecond does not cost ten.
        match ended_rx.recv_timeout(POLL) {
            Ok(()) => streams_ended += 1,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                streams_ended = 2;
                thread::sleep(idle);
                idle = (idle * 2).min(POLL);
            }
        }
    }
    let stdout = out
        .join()
        .map_err(|_| anyhow::anyhow!("stdout capture thread panicked"))?;
    let stderr = err
        .join()
        .map_err(|_| anyhow::anyhow!("stderr capture thread panicked"))?;
    Ok(Captured {
        stdout_gap: stdout.gap,
        stderr_gap: stderr.gap,
        stdout: stdout.saved,
        stderr: stderr.saved,
        status: status.expect("capture completes only after reaping its child"),
        interrupted,
        timed_out,
        capped: stdout.gap.is_some() || stderr.gap.is_some(),
        drain_incomplete: forced_drain_stop || stdout.incomplete || stderr.incomplete,
    })
}

#[cfg(not(unix))]
pub fn capture(
    _command: &mut Command,
    _timeout: Duration,
    _limit: usize,
    _cancel: Arc<AtomicBool>,
) -> Result<Captured> {
    anyhow::bail!("command capture currently requires Unix nonblocking pipes")
}

pub fn exit_code(result: &Captured) -> i32 {
    if result.interrupted {
        return 130;
    }
    if result.timed_out {
        return 124;
    }
    result.status.code().unwrap_or_else(|| {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            128 + result.status.signal().unwrap_or(1)
        }
        #[cfg(not(unix))]
        {
            1
        }
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// What follows a refusal to execute a script, on the systems whose
    /// `execvp` already does it as well, where no run of a script shows it.
    #[test]
    fn the_shell_runs_a_script_as_the_command_would_have() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin dir");
        std::fs::create_dir(&bin).unwrap();
        let file = |name: &str, bytes: &[u8], mode: u32| {
            let path = bin.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        file(
            "script",
            b"echo \"$# $1 $KEPT ${GONE-unset} $PWD\"\nexit 5\n",
            0o755,
        );
        file("notes", b"echo no\n", 0o644);
        file("foreign", b"\x7fELF\x02\x01\x01\0\0\n", 0o755);
        let here = dir.path().canonicalize().unwrap();
        for program in ["bin dir/script", "script"] {
            let mut command = Command::new(program);
            command
                .args(["one two", "-x"])
                .env("PATH", "missing:bin dir")
                .env("KEPT", "kept")
                .env_remove("GONE")
                .current_dir(&here);
            let mut shell = by_shell(&command).expect(program);
            assert_eq!(shell.get_program(), "/bin/sh");
            let output = shell.output().unwrap();
            let printed = String::from_utf8_lossy(&output.stdout);
            let expected = format!("2 one two kept unset {}\n", here.display());
            assert_eq!(printed, expected, "{program}: {output:?}");
            assert_eq!(output.status.code(), Some(5));
        }
        for program in ["foreign", "notes", "missing", "bin dir/foreign"] {
            let mut command = Command::new(program);
            command.env("PATH", "bin dir").current_dir(&here);
            assert!(by_shell(&command).is_none(), "{program}");
        }
    }
}
