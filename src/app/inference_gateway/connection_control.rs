//! Bounded real connection ownership, original deadlines and cancellation.
//! EOF alone cannot identify a disconnect: a client may half-close its writer.

use super::request_policy::StopReason;
use std::io::{self, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const DEADLINE: u8 = 2;

/// Captured once at accept, then shared unchanged with the actual handler.
/// Closing a socket cannot forcibly stop arbitrary Rust/OS work; its owner
/// continues occupying the registry slot until the closure really returns.
pub(super) struct Lifetime {
    pub(super) started: Instant,
    pub(super) limit: Duration,
    pub(super) deadline: Instant,
    pub(super) cancelled: Arc<AtomicBool>,
    stopped: AtomicU8,
}

impl Lifetime {
    pub(super) fn new(started: Instant, limit: Duration, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            started,
            limit,
            deadline: started.checked_add(limit).unwrap_or(started),
            cancelled,
            stopped: AtomicU8::new(RUNNING),
        }
    }

    fn record(&self, reason: u8) -> StopReason {
        let first = self
            .stopped
            .compare_exchange(RUNNING, reason, Ordering::AcqRel, Ordering::Acquire)
            .unwrap_or_else(|first| first);
        let first = if first == RUNNING { reason } else { first };
        if first == CANCELLED {
            StopReason::Cancelled
        } else {
            StopReason::Deadline
        }
    }

    pub(super) fn reason(&self) -> Option<StopReason> {
        match self.stopped.load(Ordering::Acquire) {
            CANCELLED => Some(StopReason::Cancelled),
            DEADLINE => Some(StopReason::Deadline),
            _ if self.cancelled.load(Ordering::Acquire) => Some(self.record(CANCELLED)),
            _ if Instant::now() >= self.deadline => Some(self.record(DEADLINE)),
            _ => None,
        }
    }

    fn cancel(&self) {
        let reason = self.reason().unwrap_or_else(|| self.record(CANCELLED));
        // Publish cancellation before socket shutdown; guarded IO observes the flag.
        // Deadline must not become cancellation during a later sweep or Drop.
        if reason == StopReason::Cancelled {
            self.cancelled.store(true, Ordering::Release);
        }
    }
}

pub(super) struct Connection {
    socket: TcpStream,
    pub(super) lifetime: Arc<Lifetime>,
    // The transport/admission APIs share exactly this flag with the lifetime.
    pub(super) cancelled: Arc<AtomicBool>,
    shutdown: AtomicBool,
}

impl Connection {
    fn shutdown(&self) {
        if !self.shutdown.swap(true, Ordering::AcqRel) {
            let _ = self.socket.shutdown(Shutdown::Both);
        }
    }
    fn cancel(&self) {
        self.lifetime.cancel();
        self.shutdown();
    }
}

pub(super) struct Connections {
    entries: Vec<Weak<Connection>>,
}

impl Connections {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(super::MAX_CONNECTIONS),
        }
    }

    #[cfg(test)]
    fn track(&mut self, socket: &TcpStream) -> io::Result<Option<Arc<Connection>>> {
        self.track_at(socket, Instant::now(), super::upstream_request_timeout())
    }

    // Only accept mutates the registry. Weak observers never prolong ownership.
    pub(super) fn track_at(
        &mut self,
        socket: &TcpStream,
        started: Instant,
        limit: Duration,
    ) -> io::Result<Option<Arc<Connection>>> {
        if self.entries.len() >= super::MAX_CONNECTIONS {
            return Ok(None);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let connection = Arc::new(Connection {
            socket: socket.try_clone()?,
            lifetime: Arc::new(Lifetime::new(started, limit, Arc::clone(&cancelled))),
            cancelled,
            shutdown: AtomicBool::new(false),
        });
        self.entries.push(Arc::downgrade(&connection));
        Ok(Some(connection))
    }

    pub(super) fn sweep(&mut self) {
        self.entries.retain(|entry| {
            let Some(connection) = entry.upgrade() else {
                return false;
            };
            if connection.lifetime.reason().is_some() {
                connection.shutdown();
            } else if socket_failed(&connection.socket) {
                connection.cancel();
            }
            true
        });
    }
}

impl Drop for Connections {
    fn drop(&mut self) {
        for connection in self.entries.iter().filter_map(Weak::upgrade) {
            connection.cancel();
        }
    }
}

fn overload_response() -> String {
    // Only fixed server literals, no peer-controlled size or metadata.
    let body = serde_json::json!({"type":"error","error":{"type":"api_error",
        "code":"himind_gateway_busy","request_id":"","message":"本机推理网关连接数已满"}})
    .to_string();
    format!("HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
}

/// Never hold up accept/monitor for an unread rejected peer. A single write
/// may accept only a prefix (or nothing); no retry, write_all or flush follows.
pub(super) fn reject_overload(mut socket: TcpStream) {
    if socket.set_nonblocking(true).is_ok() {
        let _ = socket.write(overload_response().as_bytes());
    }
}

#[cfg(test)]
#[path = "connection_control_tests.rs"]
mod tests;

// On Windows SO_ERROR may remain zero after a real reset. Poll without reading
// or changing blocking mode. HUP alone is also a valid write-half-close.
#[cfg(windows)]
fn socket_failed(socket: &TcpStream) -> bool {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        WSAPoll, POLLERR, POLLNVAL, POLLRDNORM, WSAPOLLFD,
    };
    let mut descriptor = WSAPOLLFD {
        fd: socket.as_raw_socket() as _,
        events: POLLRDNORM,
        revents: 0,
    };
    // SAFETY: one initialized descriptor owns a live socket; zero timeout.
    let result = unsafe { WSAPoll(&mut descriptor, 1, 0) };
    result < 0 || descriptor.revents & (POLLERR | POLLNVAL) != 0
}

#[cfg(not(windows))]
fn socket_failed(socket: &TcpStream) -> bool {
    !matches!(socket.take_error(), Ok(None))
}
