//! bottle-runner's `vm exec` end to end, against the agent listening on a unix socket. The agent is
//! another package's program, so `cargo xtask test` builds it and says where.
//!
//! Linux only: the agent is Linux's.
#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rustix::termios::LocalModes;

/// bottle-runner, given `args`, under `vm` unless they're one of its other commands (disk, boot).
fn bottle_runner(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bottle-runner"));
    if !matches!(args.first(), Some(&"disk" | &"boot")) {
        command.arg("vm");
    }
    command.args(args);
    command
}

/// bottle-agent, as `cargo xtask test` built it.
fn agent_binary() -> PathBuf {
    given("XTASK_BOTTLE_AGENT")
}

/// A program `cargo xtask test` built for these tests, at the path it gave in `var`.
fn given(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "${var} isn't set: these tests run with `cargo xtask test`, which builds what they run"
        )
    })
}

struct Agent {
    child: Child,
    dir: PathBuf,
}

impl Agent {
    fn start() -> Agent {
        Agent::start_with(None)
    }

    /// An agent that may have only `open_files` descriptors open, if Some.
    fn start_with(open_files: Option<u64>) -> Agent {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bottle-vm-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("exec.sock");
        let mut command = Command::new(agent_binary());
        command.arg("--unix").arg(&socket);
        if let Some(n) = open_files {
            use rustix::process::{Resource, Rlimit, setrlimit};
            // SAFETY: setrlimit between fork and exec, a system call with no allocation.
            unsafe {
                command.pre_exec(move || {
                    let limit = Rlimit {
                        current: Some(n),
                        maximum: Some(n),
                    };
                    setrlimit(Resource::Nofile, limit)?;
                    Ok(())
                });
            }
        }
        let child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "the agent didn't listen");
            thread::sleep(Duration::from_millis(10));
        }
        Agent { child, dir }
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("exec.sock")
    }

    /// `vm exec`, for this agent, with `args` after the socket.
    fn exec(&self, args: &[&str]) -> Command {
        let mut command = bottle_runner(&["exec", "--socket"]);
        command.arg(self.socket()).args(args);
        command
    }

    fn output(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut child = self
            .exec(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let stdin = stdin.to_vec();
        let feeder = thread::spawn(move || {
            let _ = input.write_all(&stdin);
        });
        let output = child.wait_with_output().unwrap();
        feeder.join().unwrap();
        output
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn passes_output_and_status_through() {
    let agent = Agent::start();
    let out = agent.output(&["sh", "-c", "echo out; echo err >&2; exit 7"], b"");
    assert_eq!(text(&out.stdout), "out\n");
    assert_eq!(text(&out.stderr), "err\n");
    assert_eq!(out.status.code(), Some(7));
}

#[test]
fn passes_stdin_through_to_its_end() {
    let agent = Agent::start();
    let data: Vec<u8> = (0..2_000_000u32).map(|i| (i % 253) as u8).collect();
    let out = agent.output(&["--", "cat"], &data);
    assert!(
        out.stdout == data,
        "{} bytes back of {}",
        out.stdout.len(),
        data.len()
    );
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn exits_128_and_the_signal_for_a_command_a_signal_killed() {
    let agent = Agent::start();
    assert_eq!(
        agent
            .output(&["sh", "-c", "kill -KILL $$"], b"")
            .status
            .code(),
        Some(137)
    );
}

#[test]
fn sets_the_environment_and_working_directory() {
    let agent = Agent::start();
    let out = agent.output(
        &[
            "-e",
            "A=one two",
            "-w",
            "/tmp",
            "sh",
            "-c",
            "echo \"$A\"; pwd",
        ],
        b"",
    );
    assert_eq!(text(&out.stdout), "one two\n/tmp\n");
}

#[test]
fn exits_255_saying_why_when_the_command_cant_run() {
    let agent = Agent::start();
    let out = agent.output(&["/no/such/program"], b"");
    assert_eq!(out.status.code(), Some(255));
    assert!(
        text(&out.stderr).starts_with("bottle-runner: /no/such/program: "),
        "{}",
        text(&out.stderr)
    );

    let out = bottle_runner(&["exec", "--socket", "/no/such/socket", "true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255));
    assert!(text(&out.stderr).starts_with("bottle-runner: "));

    let out = bottle_runner(&["exec", "--socket", "/s"]).output().unwrap();
    assert_eq!(out.status.code(), Some(255));
    assert!(text(&out.stderr).contains("usage: bottle-runner vm create"));
}

#[test]
fn passes_signals_on_to_a_command_without_a_terminal() {
    let agent = Agent::start();
    let script = "trap 'echo got TERM; exit 0' TERM; echo ready; while :; do sleep 0.05; done";
    let mut child = agent
        .exec(&["sh", "-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = Vec::new();
    read_until(&mut stdout, &mut seen, "ready\n");
    let pid = rustix::process::Pid::from_child(&child);
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    read_until(&mut stdout, &mut seen, "got TERM\n");
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

/// Reads into `seen` until it holds `wanted`, for at most 5 seconds.
fn read_until(r: &mut impl Read, seen: &mut Vec<u8>, wanted: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0; 4096];
    while !text(seen).contains(wanted) {
        assert!(
            Instant::now() < deadline,
            "waiting for {wanted:?}, saw {:?}",
            text(seen)
        );
        match r.read(&mut buf) {
            Ok(0) => panic!("ended waiting for {wanted:?}, saw {:?}", text(seen)),
            Ok(n) => seen.extend_from_slice(&buf[..n]),
            Err(e) if e.raw_os_error() == Some(libc::EIO) => {
                panic!("terminal closed waiting for {wanted:?}")
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// A terminal, as a person would run bottle-runner in: its master side for the test, and the side
/// bottle-runner gets.
fn terminal(rows: u16, cols: u16) -> (OwnedFd, OwnedFd) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(std::ffi::OsStr::from_bytes(name.as_bytes()))
        .unwrap();
    resize(&master, rows, cols);
    (master, slave.into())
}

fn resize(master: &OwnedFd, rows: u16, cols: u16) {
    let size = rustix::termios::Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    rustix::termios::tcsetwinsize(master, size).unwrap();
}

/// Whether `fd`'s terminal has all of `modes` on.
fn has(fd: &OwnedFd, modes: LocalModes) -> bool {
    rustix::termios::tcgetattr(fd)
        .unwrap()
        .local_modes
        .contains(modes)
}

/// Whether `fd`'s terminal has none of `modes` on.
fn has_none(fd: &OwnedFd, modes: LocalModes) -> bool {
    !rustix::termios::tcgetattr(fd)
        .unwrap()
        .local_modes
        .intersects(modes)
}

/// The terminal on stdin made the controlling terminal of a session of its own, as a person's
/// shell has it: bottle-runner's own.
fn in_terminal(command: &mut Command) {
    // SAFETY: setsid and TIOCSCTTY between fork and exec, system calls with no allocation.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
}

#[test]
fn gives_the_command_this_terminal_raw_and_sized_and_sets_it_back() {
    let agent = Agent::start();
    let (master, slave) = terminal(30, 100);
    assert!(has(&slave, LocalModes::ICANON));

    let mut command = agent.exec(&["-t", "sh", "-c", "stty size; read line; stty size"]);
    let end = |fd: &OwnedFd| Stdio::from(fd.try_clone().unwrap());
    command
        .stdin(end(&slave))
        .stdout(end(&slave))
        .stderr(end(&slave));
    in_terminal(&mut command);
    let mut child = command.spawn().unwrap();
    let mut screen = File::from(master.try_clone().unwrap());
    let mut seen = Vec::new();
    read_until(&mut screen, &mut seen, "30 100");
    // Raw while the command runs: typing goes to it as it is.
    assert!(has_none(&slave, LocalModes::ICANON | LocalModes::ECHO));

    // Bottle-vm, in the foreground, gets SIGWINCH.
    resize(&master, 40, 120);
    thread::sleep(Duration::from_millis(300));
    screen.write_all(b"go\r").unwrap();
    read_until(&mut screen, &mut seen, "40 120");
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert!(
        has(&slave, LocalModes::ICANON),
        "the terminal wasn't set back"
    );
}

#[test]
fn what_the_command_leaves_on_in_this_terminal_is_turned_off() {
    let agent = Agent::start();
    let (master, slave) = terminal(30, 100);
    // As Claude does, and is cut off from the terminal with it all still on.
    let left = r"printf '\033[?1049h\033[>1u\033[?2004h\033[?25lleft'";
    let mut command = agent.exec(&["-t", "sh", "-c", left]);
    command
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave.try_clone().unwrap());
    in_terminal(&mut command);
    let mut child = command.spawn().unwrap();
    drop(command);
    let (mut master, mut seen) = (File::from(master), Vec::new());
    read_until(&mut master, &mut seen, "left");
    for off in ["\x1b[?1047l", "\x1b[<99u", "\x1b[?2004l", "\x1b[?25h"] {
        read_until(&mut master, &mut seen, off);
    }
    assert!(child.wait().unwrap().success());
    // Not into a pipe: that's the command's output, whole.
    let mut command = agent.exec(&["-t", "printf", "all"]);
    command.stdin(slave);
    in_terminal(&mut command);
    assert_eq!(text(&command.output().unwrap().stdout), "all");
}

#[test]
fn ctrl_c_typed_interrupts_the_command() {
    let agent = Agent::start();
    let (master, slave) = terminal(30, 100);
    let mut command = agent.exec(&[
        "-t",
        "sh",
        "-c",
        "trap 'echo interrupted; exit 3' INT; echo ready; while :; do sleep 0.1; done",
    ]);
    let end = |fd: &OwnedFd| Stdio::from(fd.try_clone().unwrap());
    command
        .stdin(end(&slave))
        .stdout(end(&slave))
        .stderr(end(&slave));
    in_terminal(&mut command);
    let mut child = command.spawn().unwrap();
    let mut screen = File::from(master.try_clone().unwrap());
    let mut seen = Vec::new();
    read_until(&mut screen, &mut seen, "ready");
    // Raw here, so it's the command's terminal that makes it SIGINT.
    screen.write_all(b"\x03").unwrap();
    read_until(&mut screen, &mut seen, "interrupted");
    assert_eq!(child.wait().unwrap().code(), Some(3));
}

#[test]
fn running_out_of_descriptors_passes_and_the_agent_serves_on() {
    // Booted, the agent serving no more powers the VM off: a burst of connections (the bottle's
    // network, DNS lookups) that ran it out of descriptors did, once.
    let mut agent = Agent::start_with(Some(40));
    let held: Vec<UnixStream> = (0..100)
        .map(|_| UnixStream::connect(agent.socket()).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(300));
    assert!(agent.child.try_wait().unwrap().is_none(), "the agent ended");
    drop(held);
    thread::sleep(Duration::from_millis(300));
    let out = agent.output(&["echo", "still here"], b"");
    assert_eq!(text(&out.stdout), "still here\n");
}

#[test]
fn gives_a_terminal_even_when_stdin_isnt_one() {
    let agent = Agent::start();
    let out = agent.output(&["-t", "sh", "-c", "test -t 1 && stty size"], b"");
    assert_eq!(text(&out.stdout), "24 80\r\n");
    assert_eq!(out.status.code(), Some(0));
}
