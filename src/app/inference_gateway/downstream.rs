//! Local socket acceptance facts, never an acknowledgement by the peer application.
//! This bounded state is independent of the best-effort trace collector.
use serde::Serialize;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Prepare,
    Write,
    Flush,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum FailureKind {
    WriteZero,
    BrokenPipe,
    Reset,
    Aborted,
    Timeout,
    Other,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct Failure {
    operation: Operation,
    kind: FailureKind,
}

impl Failure {
    fn encode(operation: Operation, kind: io::ErrorKind) -> u16 {
        let operation = match operation {
            Operation::Prepare => 1,
            Operation::Write => 2,
            Operation::Flush => 3,
        };
        let kind = match kind {
            io::ErrorKind::WriteZero => 1,
            io::ErrorKind::BrokenPipe => 2,
            io::ErrorKind::ConnectionReset => 3,
            io::ErrorKind::ConnectionAborted => 4,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => 5,
            _ => 6,
        };
        operation * 16 + kind
    }
    fn decode(value: u16) -> Option<Self> {
        if value == 0 {
            return None;
        }
        Some(Self {
            operation: match value / 16 {
                1 => Operation::Prepare,
                2 => Operation::Write,
                _ => Operation::Flush,
            },
            kind: match value % 16 {
                1 => FailureKind::WriteZero,
                2 => FailureKind::BrokenPipe,
                3 => FailureKind::Reset,
                4 => FailureKind::Aborted,
                5 => FailureKind::Timeout,
                _ => FailureKind::Other,
            },
        })
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub(super) struct Snapshot {
    pub(super) write_calls: u64,
    pub(super) bytes_accepted: u64,
    pub(super) flush_calls: u64,
    pub(super) flushes_succeeded: u64,
    pub(super) failure: Option<Failure>,
}

#[derive(Debug, Default)]
pub(super) struct State {
    write_calls: AtomicU64,
    bytes_accepted: AtomicU64,
    flush_calls: AtomicU64,
    flushes_succeeded: AtomicU64,
    failure: AtomicU16,
    result_status: AtomicU16,
    upstream_status: AtomicU16,
}

fn add(value: &AtomicU64, count: u64) {
    let mut current = value.load(Ordering::Relaxed);
    loop {
        match value.compare_exchange_weak(
            current,
            current.saturating_add(count),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}
impl State {
    pub(super) fn failed(&self) -> bool {
        self.failure.load(Ordering::Relaxed) != 0
    }
    pub(super) fn result(&self, status: u16) {
        self.result_status.store(status, Ordering::Relaxed);
    }
    pub(super) fn upstream(&self, status: u16) {
        self.upstream_status.store(status, Ordering::Relaxed);
    }
    pub(super) fn statuses(&self) -> (Option<u16>, Option<u16>) {
        let present = |value| if value == 0 { None } else { Some(value) };
        (
            present(self.result_status.load(Ordering::Relaxed)),
            present(self.upstream_status.load(Ordering::Relaxed)),
        )
    }
    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            write_calls: self.write_calls.load(Ordering::Relaxed),
            bytes_accepted: self.bytes_accepted.load(Ordering::Relaxed),
            flush_calls: self.flush_calls.load(Ordering::Relaxed),
            flushes_succeeded: self.flushes_succeeded.load(Ordering::Relaxed),
            failure: Failure::decode(self.failure.load(Ordering::Relaxed)),
        }
    }
}

/// Admitted response producers use Write; this recorder owns their socket writes.
pub(super) struct Recorder<W> {
    inner: W,
    state: Option<Arc<State>>,
}
impl<W> Recorder<W> {
    pub(super) fn new(inner: W, state: Option<Arc<State>>) -> Self {
        Self { inner, state }
    }
    fn ensure_open(&self) -> io::Result<()> {
        if self.state.as_ref().is_some_and(|s| s.failed()) {
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "downstream_already_failed",
            ))
        } else {
            Ok(())
        }
    }
    fn fail(&self, error: io::Error, operation: Operation) -> io::Error {
        if let Some(state) = &self.state {
            let _ = state.failure.compare_exchange(
                0,
                Failure::encode(operation, error.kind()),
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            // Local delivery cannot establish provider ill-health or retry rights.
            super::request_runtime::abandon_route_outcome();
        }
        error
    }
}
impl<W: Write> Write for Recorder<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.ensure_open()?;
        if bytes.is_empty() {
            return Ok(0);
        }
        if let Some(s) = &self.state {
            add(&s.write_calls, 1);
        }
        match self.inner.write(bytes) {
            Ok(0) => Err(self.fail(
                io::Error::new(io::ErrorKind::WriteZero, "downstream_write_zero"),
                Operation::Write,
            )),
            Ok(count) if count <= bytes.len() => {
                if let Some(s) = &self.state {
                    add(&s.bytes_accepted, count as u64);
                }
                Ok(count)
            }
            Ok(_) => Err(self.fail(
                io::Error::other("downstream_invalid_write_count"),
                Operation::Write,
            )),
            // write_all may retry; Wire rechecks the original deadline each time.
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
            Err(error) => Err(self.fail(error, Operation::Write)),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.ensure_open()?;
        if let Some(s) = &self.state {
            add(&s.flush_calls, 1);
        }
        match self.inner.flush() {
            Ok(()) => {
                if let Some(s) = &self.state {
                    add(&s.flushes_succeeded, 1);
                }
                Ok(())
            }
            Err(error) => Err(self.fail(error, Operation::Flush)),
        }
    }
}

// A successful shutdown is not a portable cancellation primitive for a
// pending synchronous read/write (including Windows loopback). Never leave a
// native blocking call pending: poll only WouldBlock, checking the SAME logical
// deadline/cancellation before every operation. A partial write is returned
// immediately so write_all advances its offset and never resends that prefix.
struct Socket<'a> {
    stream: &'a mut TcpStream,
    guarded: bool,
}
impl Socket<'_> {
    fn io<T>(
        &mut self,
        mut operation: impl FnMut(&mut TcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        if !self.guarded {
            return operation(self.stream);
        }
        self.stream.set_nonblocking(true)?;
        loop {
            let remaining = super::request_runtime::remaining_read_timeout()?;
            match operation(self.stream) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(remaining.min(Duration::from_millis(10)));
                }
                result => return result,
            }
        }
    }
}
impl Read for Socket<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.io(|stream| stream.read(bytes))
    }
}
impl Write for Socket<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.io(|stream| stream.write(bytes))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.io(|stream| stream.flush())
    }
}

/// No DerefMut or socket escape: admitted reads and every response write,
/// including 100 Continue and rejected requests, pass through this boundary.
pub(super) struct Wire<'a> {
    output: Recorder<Socket<'a>>,
}
impl<'a> Wire<'a> {
    pub(super) fn new(stream: &'a mut TcpStream) -> Self {
        Self {
            output: Recorder::new(
                Socket {
                    stream,
                    guarded: true,
                },
                super::request_runtime::delivery_state(),
            ),
        }
    }
    #[cfg(test)]
    pub(super) fn fixture(stream: &'a mut TcpStream) -> Self {
        Self {
            output: Recorder::new(
                Socket {
                    stream,
                    guarded: false,
                },
                None,
            ),
        }
    }
    pub(super) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.output.inner.stream.local_addr()
    }
    fn prepare(&self) -> io::Result<()> {
        self.output.ensure_open()?;
        if !self.output.inner.guarded {
            return Ok(());
        }
        super::request_runtime::remaining_read_timeout()
            .map(|_| ())
            .map_err(|error| self.output.fail(error, Operation::Prepare))
    }
}
impl Read for Wire<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.output.inner.read(bytes)
    }
}
impl Write for Wire<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.prepare()?;
        self.output.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.prepare()?;
        self.output.flush()
    }
}

#[cfg(test)]
#[path = "downstream_tests.rs"]
mod tests;
