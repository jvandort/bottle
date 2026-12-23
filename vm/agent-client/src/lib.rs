//! The host's side of running a command in a bottle's VM: connect to the agent there (through the
//! unix socket its vsock port is bridged to), run one command, and pass its stdin, output, window
//! sizes and signals through until it exits.

use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;

use bottle_agent_proto::wakeup::{Rechecking, recheck};
pub use bottle_agent_proto::{Exit, Start, WinSize};
use bottle_agent_proto::{ToGuest, ToHost};

/// Stdin is sent in pieces of at most this much.
const CHUNK: usize = 64 * 1024;

/// What the caller has for the command while it runs, besides stdin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Resize(WinSize),
    Signal(i32),
}

/// Why a command didn't run to its exit.
#[derive(Debug)]
pub enum Error {
    /// Connecting to the agent, or talking to it, failed.
    Io(io::Error),
    /// The agent couldn't run the command, and said why.
    Agent(String),
    /// The agent closed the connection before the command's exit.
    NoExit,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Agent(message) => write!(f, "{message}"),
            Error::NoExit => write!(f, "the agent went away before the command exited"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// Runs `start` through the agent listening at `socket`, until the command exits.
///
/// Stdin is read on a thread of its own, until it ends, and that end passed on; what comes from
/// `controls` is passed on as it comes. Neither thread is waited for: one blocked reading a
/// terminal would hold the exit up.
///
/// The exit is the last the agent sends, after all of the output, so it's where this stops: it
/// doesn't wait for the stream's end, which macOS can fail to wake a read for (see
/// bottle_agent_proto::wakeup), and it closes the connection, which is what the agent waits for.
/// Reads are rechecked all the same, for the agent's end without an exit.
pub fn run(
    socket: &Path,
    start: Start,
    stdin: impl Read + Send + 'static,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    controls: Receiver<Control>,
) -> Result<Exit, Error> {
    let mut conn = UnixStream::connect(socket)?;
    recheck(&conn)?;
    ToGuest::Start(start).write(&mut conn)?;
    let outgoing = Arc::new(Mutex::new(conn.try_clone()?));
    {
        let outgoing = Arc::clone(&outgoing);
        thread::spawn(move || send_stdin(stdin, &outgoing));
    }
    {
        let outgoing = Arc::clone(&outgoing);
        thread::spawn(move || {
            for control in controls {
                let message = match control {
                    Control::Resize(size) => ToGuest::Resize(size),
                    Control::Signal(signal) => ToGuest::Signal(signal),
                };
                if message
                    .write(&mut *outgoing.lock().unwrap_or_else(|e| e.into_inner()))
                    .is_err()
                {
                    return;
                }
            }
        });
    }
    let exit = receive(&conn, stdout, stderr);
    // Closed for the threads' clones too, which may live on: the agent's waiting for it.
    let _ = conn.shutdown(std::net::Shutdown::Both);
    exit
}

/// What the agent sends on `conn`, the command's output to `stdout` and `stderr`, up to its exit.
fn receive(
    conn: &UnixStream,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, Error> {
    let mut conn = Rechecking(conn);
    while let Some(message) = ToHost::read(&mut conn)? {
        match message {
            ToHost::Started { .. } => {}
            ToHost::Stdout(data) => {
                stdout.write_all(&data)?;
                stdout.flush()?;
            }
            ToHost::Stderr(data) => {
                stderr.write_all(&data)?;
                stderr.flush()?;
            }
            ToHost::Exit(e) => return Ok(e),
            ToHost::Error(message) => return Err(Error::Agent(message)),
        }
    }
    Err(Error::NoExit)
}

/// Stops the VM whose agent listens at `socket` (see ToGuest::Stop): once this returns, the
/// bottle's disk is clean, and the VM is ending.
pub fn stop(socket: &Path) -> Result<(), Error> {
    let mut conn = UnixStream::connect(socket)?;
    recheck(&conn)?;
    ToGuest::Stop.write(&mut conn)?;
    match ToHost::read(&mut Rechecking(&conn))? {
        Some(ToHost::Exit(Exit::Code(0))) => Ok(()),
        Some(ToHost::Error(message)) => Err(Error::Agent(message)),
        _ => Err(Error::NoExit),
    }
}

fn send_stdin(mut stdin: impl Read, outgoing: &Mutex<UnixStream>) {
    let mut buf = vec![0; CHUNK];
    loop {
        let message = match stdin.read(&mut buf) {
            Ok(0) => ToGuest::StdinEof,
            Ok(n) => ToGuest::Stdin(buf[..n].to_vec()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            // Stdin that can't be read is stdin that's ended.
            Err(_) => ToGuest::StdinEof,
        };
        let end = message == ToGuest::StdinEof;
        if message
            .write(&mut *outgoing.lock().unwrap_or_else(|e| e.into_inner()))
            .is_err()
            || end
        {
            return;
        }
    }
}

/// Runs `start` to its end, with no input: what it said on its stdout, its stderr to this process's.
/// An error unless it exits 0, saying how it ended.
pub fn output(socket: &Path, start: Start) -> io::Result<Vec<u8>> {
    let argv = start.argv.clone();
    let (_, controls) = std::sync::mpsc::channel();
    let mut said = Vec::new();
    let exit = run(
        socket,
        start,
        io::empty(),
        &mut said,
        &mut io::stderr(),
        controls,
    )
    .map_err(|e| io::Error::other(format!("{argv:?}: {e}")))?;
    match exit {
        Exit::Code(0) => Ok(said),
        exit => Err(io::Error::other(format!("{argv:?}: {exit:?}"))),
    }
}

/// Runs `start` to its end, `stdin` its input, its output (both streams) to this process's stderr:
/// what a command run for its effect shows as it goes. An error unless it exits 0, saying how it
/// ended.
pub fn run_to_stderr(
    socket: &Path,
    start: Start,
    stdin: impl Read + Send + 'static,
) -> io::Result<()> {
    let argv = start.argv.clone();
    let (_, controls) = std::sync::mpsc::channel();
    let exit = run(
        socket,
        start,
        stdin,
        &mut io::stderr(),
        &mut io::stderr(),
        controls,
    )
    .map_err(|e| io::Error::other(format!("{argv:?}: {e}")))?;
    match exit {
        Exit::Code(0) => Ok(()),
        exit => Err(io::Error::other(format!("{argv:?}: {exit:?}"))),
    }
}

/// Waits for the agent at `socket` to answer, as long as `alive` says what it runs in is there,
/// at most `timeout`.
pub fn wait_for_agent(
    socket: &Path,
    timeout: std::time::Duration,
    mut alive: impl FnMut() -> bool,
) -> io::Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let (_, controls) = std::sync::mpsc::channel();
        let start = Start {
            argv: vec!["true".into()],
            ..Start::default()
        };
        // Any answer: a VM with nothing installed has no `true` to run, and says so.
        match run(
            socket,
            start,
            io::empty(),
            &mut io::sink(),
            &mut io::sink(),
            controls,
        ) {
            Ok(_) | Err(Error::Agent(_)) => return Ok(()),
            Err(_) => {}
        }
        if !alive() {
            return Err(io::Error::other("the VM ended before its agent answered"));
        }
        if std::time::Instant::now() > deadline {
            return Err(io::Error::other("the VM's agent didn't answer"));
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The exit status a shell gives a command that ended so: its code, or 128 and the signal.
pub fn status(exit: Exit) -> i32 {
    match exit {
        Exit::Code(code) => code,
        Exit::Signal(signal) => 128 + signal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_the_code_or_128_and_the_signal() {
        assert_eq!(status(Exit::Code(0)), 0);
        assert_eq!(status(Exit::Code(7)), 7);
        assert_eq!(status(Exit::Signal(9)), 137);
    }
}
