use super::*;
use std::collections::VecDeque;

#[derive(Default)]
struct Sink {
    writes: VecDeque<io::Result<usize>>,
    flush_error: Option<io::ErrorKind>,
    calls: usize,
    flushes: usize,
}
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.calls += 1;
        self.writes.pop_front().unwrap_or(Ok(bytes.len()))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        self.flush_error.map_or(Ok(()), |kind| {
            Err(io::Error::new(kind, "secret-error-must-not-be-serialized"))
        })
    }
}
#[test]
fn partial_writes_count_only_locally_accepted_bytes_and_write_zero_is_permanent() {
    let state = Arc::new(State::default());
    let sink = Sink {
        writes: VecDeque::from([Ok(2), Ok(1), Ok(0)]),
        ..Sink::default()
    };
    let mut out = Recorder::new(sink, Some(Arc::clone(&state)));
    assert_eq!(
        out.write_all(b"abcdef").unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    assert!(out.write_all(b"later").is_err());
    assert!(out.flush().is_err());
    let facts = state.snapshot();
    assert_eq!(
        (facts.write_calls, facts.bytes_accepted, facts.flush_calls),
        (3, 3, 0)
    );
    assert_eq!((out.inner.calls, out.inner.flushes), (3, 0));
    let value = serde_json::to_value(facts).unwrap();
    assert_eq!(value["failure"]["kind"], "write_zero");
    assert_eq!(value["failure"]["operation"], "write");
}
#[test]
fn flush_failure_survives_later_status_and_never_reaches_sink_again() {
    let state = Arc::new(State::default());
    let sink = Sink {
        flush_error: Some(io::ErrorKind::BrokenPipe),
        ..Sink::default()
    };
    let mut out = Recorder::new(sink, Some(Arc::clone(&state)));
    out.write_all(b"abc").unwrap();
    assert!(out.flush().is_err());
    state.result(200);
    assert!(out.write_all(b"later").is_err());
    assert!(out.flush().is_err());
    let value = serde_json::to_value(state.snapshot()).unwrap();
    assert_eq!(value["bytes_accepted"], 3);
    assert_eq!(value["flush_calls"], 1);
    assert_eq!(value["flushes_succeeded"], 0);
    assert_eq!(value["failure"]["operation"], "flush");
    assert_eq!(value["failure"]["kind"], "broken_pipe");
    assert!(!value.to_string().contains("secret"));
    assert_eq!((out.inner.calls, out.inner.flushes), (1, 1));
}
#[test]
fn interrupted_write_can_retry_but_closed_failure_is_first_and_counters_saturate() {
    let state = Arc::new(State::default());
    state.bytes_accepted.store(u64::MAX - 1, Ordering::Relaxed);
    let sink = Sink {
        writes: VecDeque::from([
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Ok(3),
            Err(io::Error::from(io::ErrorKind::ConnectionReset)),
        ]),
        ..Sink::default()
    };
    let mut out = Recorder::new(sink, Some(Arc::clone(&state)));
    out.write_all(b"abc").unwrap();
    assert!(!state.failed());
    assert_eq!(state.snapshot().bytes_accepted, u64::MAX);
    assert!(out.write_all(b"x").is_err());
    let _ = out.fail(io::Error::from(io::ErrorKind::TimedOut), Operation::Prepare);
    assert_eq!(
        serde_json::to_value(state.snapshot()).unwrap()["failure"]["kind"],
        "reset"
    );
}
#[test]
fn successful_flush_records_local_facts_without_claiming_peer_receipt() {
    let state = Arc::new(State::default());
    let mut out = Recorder::new(Vec::<u8>::new(), Some(Arc::clone(&state)));
    out.write_all(b"abc").unwrap();
    out.flush().unwrap();
    let value = serde_json::to_value(state.snapshot()).unwrap();
    assert_eq!(value["bytes_accepted"], 3);
    assert_eq!(value["flushes_succeeded"], 1);
    assert!(value["failure"].is_null());
    assert!(!value.to_string().contains("delivered"));
}
