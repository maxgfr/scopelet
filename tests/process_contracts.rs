#![cfg(unix)]

use scopelet::process::{self, Captured};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, atomic::AtomicBool, mpsc};
use std::thread;
use std::time::{Duration, Instant};

fn capture(mut command: Command, timeout: Duration, limit: usize) -> Captured {
    // A broken implementation must fail this regression rather than hang CI.
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = process::capture(
            &mut command,
            timeout,
            limit,
            Arc::new(AtomicBool::new(false)),
        );
        let _ = sender.send(result);
    });
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("capture did not return within five seconds")
        .unwrap()
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

#[test]
fn preserves_nonzero_exit_and_separate_streams() {
    let result = capture(
        shell("printf exact-out; printf exact-err >&2; exit 7"),
        Duration::from_secs(2),
        1024,
    );
    assert_eq!(process::exit_code(&result), 7);
    assert_eq!(result.stdout, b"exact-out");
    assert_eq!(result.stderr, b"exact-err");
    assert!(!result.capped);
    assert!(!result.drain_incomplete);
}

#[test]
fn cap_discards_excess_without_preventing_command_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("completed");
    let mut command = Command::new("python3");
    command.args([
        "-c",
        "import os,sys; os.write(1,b'x'*2000000); os.write(2,b'y'*2000000); open(sys.argv[1],'w').write('done')",
        marker.to_str().unwrap(),
    ]);
    let result = capture(command, Duration::from_secs(3), 1024);
    assert_eq!(process::exit_code(&result), 0);
    assert_eq!(result.stdout, vec![b'x'; 1024]);
    assert_eq!(result.stderr, vec![b'y'; 1024]);
    assert!(result.capped);
    assert!(!result.drain_incomplete);
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "done");
}

/// The end of an output says what became of the command: past the limit the
/// first and the last lines are kept, and what is missing is counted.
#[test]
fn an_output_past_the_limit_keeps_its_head_and_its_tail() {
    let script = "i=0; while [ $i -lt 5000 ]; do echo \"line $i é\"; i=$((i+1)); done; echo 'error: the final word'; printf short >&2; exit 3";
    let raw: String = (0..5000)
        .map(|i| format!("line {i} é\n"))
        .chain(["error: the final word\n".into()])
        .collect();
    for limit in [1024, 4096, 4097, 8190, 40000] {
        let result = capture(shell(script), Duration::from_secs(4), limit);
        assert_eq!(process::exit_code(&result), 3);
        assert!(result.capped && result.stderr_gap.is_none());
        assert_eq!(result.stderr, b"short");
        let gap = result.stdout_gap.unwrap();
        assert!(result.stdout.len() <= limit && result.stdout.len() > limit - 64);
        let kept = String::from_utf8(result.stdout.clone()).unwrap();
        let (head, tail) = kept.split_at(gap.at);
        assert!(raw.starts_with(head) && raw.ends_with(tail), "{limit}");
        assert!(head.ends_with('\n') && tail.starts_with("line "));
        assert!(tail.ends_with("error: the final word\n"));
        let missing = &raw[head.len()..raw.len() - tail.len()];
        assert_eq!(gap.bytes as usize, missing.len());
        assert_eq!(gap.lines as usize, missing.lines().count());
        let marked = String::from_utf8(gap.mark(result.stdout)).unwrap();
        let marker = marked.strip_prefix(head).unwrap();
        let marker = marker.strip_suffix(tail).unwrap();
        assert_eq!(
            marker.lines().count(),
            1,
            "one line between the two: {marker:?}"
        );
        assert!(marker.contains(&format!("{} lines", gap.lines)));
    }
    // Lines of one length may end where the kept tail begins: it starts with a
    // whole one, and only what is between them goes.
    let script = "i=0; while [ $i -lt 256 ]; do printf 'head%03d\\n' $i; [ $i = 127 ] && echo middle; i=$((i+1)); done";
    let even = capture(shell(script), Duration::from_secs(4), 2048);
    let gap = even.stdout_gap.unwrap();
    assert_eq!((gap.at, gap.bytes, gap.lines), (1024, 7, 1));
    assert!(even.stdout[1024..].starts_with(b"head128\n"));
    // Exactly the limit is no overflow.
    let exact = capture(shell("printf 12345678"), Duration::from_secs(2), 8);
    assert_eq!(exact.stdout, b"12345678");
    assert!(!exact.capped && exact.stdout_gap.is_none());
    // One long line is cut between characters.
    let long = capture(
        shell("i=0; while [ $i -lt 900 ]; do printf 'aé€'; i=$((i+1)); done"),
        Duration::from_secs(4),
        1001,
    );
    let gap = long.stdout_gap.unwrap();
    assert_eq!(gap.lines, 0);
    assert_eq!(gap.bytes as usize + long.stdout.len(), 900 * 6);
    assert!(String::from_utf8(long.stdout).is_ok());
}

/// The same through the command line, at its own limit.
#[test]
fn a_run_past_the_capture_limit_still_shows_its_final_error() {
    let home = tempfile::tempdir().unwrap();
    let line = "a passing line of the build ".repeat(8);
    let script = format!(
        "yes '{line}' | head -n 170000; echo 'error: linking failed at the very end'; exit 7"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_scopelet"))
        .env("HOME", home.path())
        .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
        .args(["run", "--auto", "--", "sh", "-c", &script])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(shown.len() < 5000, "{} bytes", shown.len());
    assert!(
        shown.contains("error: linking failed at the very end"),
        "{shown}"
    );
    // Where the middle went is said whatever else there is to show.
    assert!(shown.contains(" left out here: "), "{shown}");
    let note = String::from_utf8_lossy(&output.stderr);
    assert!(
        note.contains("capture_complete=false exit_code=7"),
        "{note}"
    );
    assert!(
        note.contains("; stdout: ") && note.contains(" left out after line "),
        "{note}"
    );
}

#[test]
fn timeout_allows_term_handler_then_returns_124() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("term-received");
    // A shell installs its trap within milliseconds. An interpreter could
    // still be starting when the timeout fires on a loaded machine, and die
    // from the signal before its handler existed. The builtin `wait` returns
    // as soon as the trapped signal arrives; a `sleep` loop could start a new
    // `sleep` the group signal missed, and the shell would wait for it past
    // the grace period.
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "trap 'printf term > \"$0\"; exit 0' TERM; sleep 30 & wait",
        marker.to_str().unwrap(),
    ]);
    let start = Instant::now();
    let result = capture(command, Duration::from_secs(1), 1024);
    assert_eq!(process::exit_code(&result), 124);
    assert!(result.timed_out);
    assert!(!result.interrupted);
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "term");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn cancellation_returns_130_and_is_bounded_even_when_int_is_ignored() {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let start = Instant::now();
    let result = process::capture(
        &mut shell("trap '' INT; sleep 30"),
        Duration::from_secs(3),
        1024,
        cancel,
    )
    .unwrap();
    assert_eq!(process::exit_code(&result), 130);
    assert!(result.interrupted);
    assert!(!result.timed_out);
    assert!(start.elapsed() < Duration::from_secs(2));
}

struct Descendant(PathBuf);
impl Drop for Descendant {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|value| value.parse::<i32>().ok())
        {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

fn pipe_holder(detached: bool) {
    // Publish readiness only after stdout is written and the PID file is closed.
    // File existence before the write races the bounded post-exit drain on CI.
    let dir = tempfile::tempdir().unwrap();
    let guard = Descendant(dir.path().join("descendant.pid"));
    let mut command = Command::new("python3");
    command.args([
        "-c",
        "import os,sys,time\npid=os.fork()\nif pid==0:\n if sys.argv[2]=='yes': os.setsid()\n os.write(1,b'grandchild')\n with open(sys.argv[1]+'.tmp','w') as marker: marker.write(str(os.getpid()))\n os.replace(sys.argv[1]+'.tmp',sys.argv[1])\n time.sleep(30)\n os._exit(0)\nwhile not os.path.exists(sys.argv[1]): time.sleep(.001)\nos._exit(7)",
        guard.0.to_str().unwrap(),
        if detached { "yes" } else { "no" },
    ]);
    let start = Instant::now();
    let result = capture(command, Duration::from_secs(3), 1024);
    assert_eq!(process::exit_code(&result), 7);
    assert_eq!(result.stdout, b"grandchild");
    assert!(result.drain_incomplete);
    assert!(!result.timed_out);
    assert!(!result.interrupted);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn parent_exit_with_inherited_pipes_keeps_parent_status() {
    pipe_holder(false);
}

#[test]
fn detached_pipe_holder_cannot_hang_reader_join() {
    pipe_holder(true);
}

#[test]
fn large_output_is_captured_at_pipe_speed() {
    // Sleeping on every empty pipe capped a stream at one buffer per poll, which
    // turned megabytes of ordinary command output into tens of seconds.
    let started = Instant::now();
    let result = capture(
        shell("head -c 4000000 /dev/zero | tr '\\0' 'a'"),
        Duration::from_secs(30),
        16 * 1024 * 1024,
    );

    assert_eq!(result.stdout.len(), 4_000_000);
    assert!(!result.capped && !result.timed_out);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "4 MB took {:?}; capture is throttled again",
        started.elapsed()
    );
}

/// A script without `#!` runs by its path and by its name, as in a shell. The
/// kernel of Linux refuses it (ENOEXEC) and leaves that to its caller; where
/// the system does it by itself this shows no more than that it still works,
/// and the unit test of `process::by_shell` proves what Linux relies on.
#[test]
fn a_script_without_an_interpreter_line_is_run_by_the_shell() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin dir");
    std::fs::create_dir(&bin).unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let path = bin.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let script = write(
        "plain-script",
        b"echo \"args: $# $1\"\necho \"var: $PLAIN\" >&2\nexit 5\n",
    );
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |program: &std::ffi::OsStr| {
        Command::new(env!("CARGO_BIN_EXE_scopelet"))
            .env("HOME", home.path())
            .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
            .env("PATH", &path)
            .env("PLAIN", "kept")
            .args(["run", "--auto", "--"])
            .arg(program)
            .args(["one two", "-x"])
            .output()
            .unwrap()
    };
    for program in [script.as_os_str(), "plain-script".as_ref()] {
        let output = run(program);
        assert_eq!(output.stdout, b"args: 2 one two\n", "{output:?}");
        assert_eq!(output.stderr, b"var: kept\n", "{output:?}");
        assert_eq!(output.status.code(), Some(5));
    }
    // The program of another machine is no script.
    #[cfg(target_os = "linux")]
    {
        let foreign = write("foreign", b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
        let output = run(foreign.as_os_str());
        assert_eq!(output.status.code(), Some(126), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("cannot execute binary file"),
            "{output:?}"
        );
    }
}

/// A signal during the cleanup that follows a complete answer ends the process
/// with the status of the command, which is what the caller waits for.
#[test]
fn a_signal_after_the_answer_keeps_the_status_of_the_command() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("cache");
    scopelet::store::Store::open(Some(cache.clone())).unwrap();
    let age = |path: &std::path::Path| {
        let month = Duration::from_secs(40 * 86400);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - month)
            .unwrap();
    };
    // Something the cleanup takes a while to read, none of it on the disk.
    for name in ["a", "b", "c", "d"] {
        let blob = cache.join("blobs").join(name.repeat(64));
        let file = std::fs::File::create(&blob).unwrap();
        file.set_len(200 << 20).unwrap();
        age(&blob);
    }
    let stamp = cache.join("last-clean");
    std::fs::write(&stamp, b"").unwrap();
    for (signal, status) in [(libc::SIGTERM, 0), (libc::SIGINT, 7)] {
        age(&stamp);
        let _ = std::fs::remove_file(cache.join("clean-index"));
        let before = std::fs::metadata(&stamp).unwrap().modified().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_scopelet"))
            .env("HOME", home.path())
            .env("SCOPELET_CACHE_DIR", &cache)
            .args(["run", "--auto", "--", "sh", "-c"])
            .arg(format!("echo done; exit {status}"))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        while std::fs::metadata(&stamp).unwrap().modified().unwrap() == before {
            assert!(started.elapsed() < Duration::from_secs(20), "no cleanup");
            std::thread::sleep(Duration::from_millis(1));
        }
        // SAFETY: signals the child just started, which has not been waited for.
        unsafe { libc::kill(child.id() as i32, signal) };
        let mut printed = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut printed).unwrap();
        assert_eq!(printed, "done\n");
        assert_eq!(child.wait().unwrap().code(), Some(status), "{signal}");
    }
}

/// The documented order: stdout whole, then stderr, unless the command joined
/// them itself.
#[test]
fn a_run_prints_stdout_then_stderr_and_a_joined_stream_in_order() {
    let home = tempfile::tempdir().unwrap();
    let script = "echo o1; echo e1 >&2; echo o2; echo e2 >&2";
    let run = |inner: String| {
        let output = Command::new("sh")
            .env("HOME", home.path())
            .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
            .args([
                "-c",
                "\"$0\" run --auto -- sh -c \"$1\" 2>&1",
                env!("CARGO_BIN_EXE_scopelet"),
                &inner,
            ])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(run(script.into()), "o1\no2\ne1\ne2\n");
    assert_eq!(run(format!("{{ {script}; }} 2>&1")), "o1\ne1\no2\ne2\n");
}

/// The binary turns SIGINT, SIGTERM and SIGHUP into a cancellation, even when
/// its caller ignored them (`nohup`, a background job): the wrapped command's
/// group is stopped and `run --auto` exits 130 instead of dying or hanging.
#[test]
fn termination_signals_cancel_a_wrapped_command() {
    let binary = env!("CARGO_BIN_EXE_scopelet");
    for (signal, ignored) in [
        (libc::SIGINT, false),
        (libc::SIGTERM, false),
        (libc::SIGHUP, false),
        (libc::SIGINT, true),
        (libc::SIGHUP, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let trap = if ignored { "trap '' INT HUP; " } else { "" };
        let mut child = Command::new("sh")
            .args([
                "-c",
                &format!("{trap}exec \"$0\" --cache-dir \"$1\" run --auto -- sleep 30"),
                binary,
                dir.path().to_str().unwrap(),
            ])
            .env("SCOPELET_EVENTS", "0")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // The handler is installed before the command starts: once `sleep`
        // runs under the binary, a signal can no longer kill it unhandled.
        let ready = Instant::now();
        while !Command::new("pgrep")
            .args(["-P", &child.id().to_string(), "sleep"])
            .output()
            .unwrap()
            .status
            .success()
        {
            assert!(
                ready.elapsed() < Duration::from_secs(10),
                "the wrapped command never started"
            );
            thread::sleep(Duration::from_millis(20));
        }
        unsafe { libc::kill(child.id() as i32, signal) };
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                panic!("signal {signal} (ignored: {ignored}) did not cancel");
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            status.code(),
            Some(130),
            "signal {signal} (ignored: {ignored})"
        );
    }
}

/// A write to a pipe that stays open and is no longer read never returns: the
/// signal itself has to end it.
#[test]
fn termination_signals_end_a_write_nobody_reads() {
    use std::io::Read;
    let home = tempfile::tempdir().unwrap();
    let raw = home.path().join("raw.bin");
    // Not UTF-8: written as it is, far more than a pipe holds.
    std::fs::write(&raw, vec![0xffu8; 4 << 20]).unwrap();
    for (args, stderr) in [
        (&["run", "--auto", "--", "cat"][..], false),
        (&["run", "--auto", "--", "sh", "-c", "cat \"$0\" >&2"], true),
        (&["compress"], false),
    ] {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_scopelet"));
            command
                .env("HOME", home.path())
                .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
                .args(args)
                .stdin(std::fs::File::open(&raw).unwrap())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            if args.len() > 1 {
                command.arg(&raw);
            }
            let mut child = command.spawn().unwrap();
            let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
            // The first byte says that the write began; the pipe then fills.
            let mut byte = [0];
            if stderr {
                err.read_exact(&mut byte).unwrap();
            } else {
                out.read_exact(&mut byte).unwrap();
            }
            thread::sleep(Duration::from_millis(50));
            unsafe { libc::kill(child.id() as i32, signal) };
            let start = Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    let _ = child.kill();
                    panic!("signal {signal} did not end {args:?}");
                }
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(status.code(), Some(130), "signal {signal}, {args:?}");
        }
    }
}

/// A host that aborts a command kills its process group. SIGKILL ends Scopelet
/// before it can stop anything, and the command has a group of its own: it kept
/// running, with its locks and ports.
#[test]
fn a_killed_wrapper_takes_its_command_with_it() {
    kill_a_wrapper(0);
}

/// The same under a host that leaves it thousands of open files: whatever the
/// numbers of its own, the guard sees their end.
#[test]
fn a_killed_wrapper_with_many_open_files_takes_its_command_with_it() {
    kill_a_wrapper(4200);
}

fn kill_a_wrapper(inherited: i32) {
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("pids");
    let mut command = Command::new(env!("CARGO_BIN_EXE_scopelet"));
    // SAFETY: only async-signal-safe calls between the fork and the exec.
    unsafe {
        command.pre_exec(move || {
            if inherited > 0 {
                let mut limit: libc::rlimit = std::mem::zeroed();
                libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
                limit.rlim_cur = limit.rlim_max.min(8192);
                if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Over those closed by the exec too, which would leave holes.
                for fd in 3..inherited {
                    if libc::dup2(2, fd) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
            }
            Ok(())
        })
    };
    let mut child = command
        .env("HOME", dir.path())
        .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
        .args(["run", "--auto", "--", "sh", "-c"])
        .arg("sleep 30 & echo $$ $! > \"$0.new\"; mv \"$0.new\" \"$0\"; wait")
        .arg(&mark)
        .process_group(0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !mark.exists() {
        assert!(started.elapsed() < Duration::from_secs(10), "never started");
        thread::sleep(Duration::from_millis(5));
    }
    // The guard starts right after the command does.
    thread::sleep(Duration::from_millis(100));
    // SAFETY: the group of the child just started, which was not waited for.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    child.wait().unwrap();
    let pids = std::fs::read_to_string(&mark).unwrap();
    let killed = Instant::now();
    for pid in pids.split_whitespace().map(|p| p.parse::<i32>().unwrap()) {
        // SAFETY: signal 0 only asks whether the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            if killed.elapsed() > Duration::from_secs(5) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
                panic!("{pid} survived its wrapper");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A process a finished command leaves behind on purpose keeps running, as it
/// does without Scopelet, and nothing of Scopelet stays with it.
#[test]
fn a_finished_command_keeps_what_it_left_running() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_scopelet"))
        .env("HOME", dir.path())
        .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
        .args(["run", "--auto", "--", "sh", "-c"])
        .arg("sleep 30 >/dev/null 2>&1 & echo $!")
        .output()
        .unwrap();
    let pid: i32 = String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    thread::sleep(Duration::from_millis(200));
    // SAFETY: the process started above; signal 0 only asks for its existence.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert!(alive, "a background process was killed");
}

/// Waiting for an input that does not come ends with the signal, and what came
/// before it is not lost.
#[test]
fn termination_signals_end_a_read_of_standard_input() {
    use std::io::{Read, Write};
    let home = tempfile::tempdir().unwrap();
    // What would be compressed, had it ended, is what was read and no more.
    let many = "building module\n".repeat(1000);
    for (args, input, expected) in [
        (&["compress"][..], "first line\n", "first line\n"),
        (&["compress"], &many, &many),
        (&["query", "--spec", "-"], "{\"version\":", ""),
    ] {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let mut child = Command::new(env!("CARGO_BIN_EXE_scopelet"))
                .env("HOME", home.path())
                .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = child.stdout.take().unwrap();
            stdin.write_all(input.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(300));
            // SAFETY: signals the child just started, not waited for yet.
            unsafe { libc::kill(child.id() as i32, signal) };
            let start = Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    let _ = child.kill();
                    panic!("signal {signal} did not end {args:?}");
                }
                thread::sleep(Duration::from_millis(10));
            };
            drop(stdin);
            assert_eq!(status.code(), Some(130), "signal {signal}, {args:?}");
            let mut printed = String::new();
            stdout.read_to_string(&mut printed).unwrap();
            assert_eq!(printed, expected, "signal {signal}, {args:?}");
        }
    }
}

/// The signal is the status even when the reader left first.
#[test]
fn an_interrupted_read_answers_130_without_a_reader() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_scopelet"))
        .env("HOME", home.path())
        .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
        .arg("compress")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    drop(child.stdout.take());
    stdin.write_all(b"first line\n").unwrap();
    thread::sleep(Duration::from_millis(300));
    // SAFETY: signals the child just started, not waited for yet.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let status = child.wait().unwrap();
    drop(stdin);
    assert_eq!(status.code(), Some(130));
}

/// Past the size it compresses, an input is passed on as it comes: a reader
/// following it does not wait for the next 64 KiB.
#[test]
fn an_oversized_input_is_passed_on_as_it_comes() {
    use std::io::{Read, Write};
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_scopelet"))
        .env("HOME", home.path())
        .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
        .arg("compress")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let size = scopelet::store::MAX_INPUT + 1;
    let (sent, received) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        let mut start = vec![0; size];
        stdout.read_exact(&mut start).unwrap();
        sent.send(()).unwrap();
        let mut end = [0; 4];
        stdout.read_exact(&mut end).unwrap();
        sent.send(()).unwrap();
        end
    });
    stdin.write_all(&vec![b'x'; size]).unwrap();
    received.recv_timeout(Duration::from_secs(20)).unwrap();
    stdin.write_all(b"end\n").unwrap();
    let followed = received.recv_timeout(Duration::from_secs(5));
    // Its end releases the reader either way.
    drop(stdin);
    assert_eq!(&reader.join().unwrap(), b"end\n");
    assert!(child.wait().unwrap().success());
    assert!(followed.is_ok(), "held back until the input ended");
}

/// One signal is enough even when nobody reads what is left to write.
#[test]
fn a_termination_signal_does_not_wait_for_a_stalled_reader() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_scopelet"))
        .env("HOME", home.path())
        .env("SCOPELET_CACHE_DIR", home.path().join("cache"))
        .arg("compress")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // Binary: passed through whole, more than a pipe holds.
    stdin.write_all(&vec![0xff; 300_000]).unwrap();
    thread::sleep(Duration::from_millis(300));
    // SAFETY: signals the child just started, not waited for yet.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            panic!("still writing after the signal");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(130));
    drop(stdin);
}
