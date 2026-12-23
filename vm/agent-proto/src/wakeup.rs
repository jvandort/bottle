//! Reading a stream from a bottle's VM on a Mac, where a read can sleep through the stream's end.
//!
//! Each stream from a VM, an exec's or a connection its bottle makes, is a unix socket here whose
//! other end libkrun writes: non-blocking, and in a kqueue. When libkrun shuts its write side
//! (shutdown(SHUT_WR)), a thread here blocked in recv() on it is now and then never woken: the end
//! is there, and any recv() after returns it at once, but the one already asleep sleeps on. A
//! macOS kernel bug, not libkrun's: two plain processes on a unix socket, the writer non-blocking
//! and in a kqueue as libkrun's is, lose about one wakeup in 2,000; others have seen it with a
//! blocking writer too, much less often. FreeBSD had one like it, its bug 300494, since fixed.
//! Apple's fix, if there is one, is in no macOS we run.
//!
//! What it cost: an image build that stopped for good after a step, the step's exit read, its
//! end never; bottle-vm waiting on the agent, the agent on bottle-vm to close.
//!
//! So a stream from a VM read to its end is read with a receive timeout (SO_RCVTIMEO) of RECHECK,
//! by [`Rechecking`], which reads again whenever one times out: a lost wakeup costs at most
//! RECHECK. An exec doesn't wait for the end at all: its exit is the last of it (see
//! bottle-agent-client).

use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// The longest a read of a stream from a VM sleeps before it looks again.
pub const RECHECK: Duration = Duration::from_secs(1);

/// Has reads of `stream`, and of its clones (the timeout is the socket's), time out after RECHECK:
/// for [`Rechecking`] to read it again.
pub fn recheck(stream: &UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(RECHECK))
}

/// Reads what it wraps as if it had no timeout: a read that times out is read again, rather than
/// an error. For a stream [`recheck`] has given one.
pub struct Rechecking<R>(pub R);

impl<R: Read> Read for Rechecking<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.0.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::Shutdown;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn a_read_that_times_out_is_read_again_until_the_end() {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        recheck(&theirs).unwrap();
        theirs
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            ours.write_all(b"late").unwrap();
            ours.shutdown(Shutdown::Write).unwrap();
        });
        let started = Instant::now();
        let mut got = Vec::new();
        Rechecking(&theirs).read_to_end(&mut got).unwrap();
        writer.join().unwrap();
        assert_eq!(got, b"late");
        assert!(started.elapsed() >= Duration::from_millis(50));
    }
}
