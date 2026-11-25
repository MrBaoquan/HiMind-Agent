use super::*;
use crate::app::inference_gateway::{
    read_success_body, send_request, upstream_client, RequestScope,
};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

fn settings(url: &str, timeout: u64, proxy: u8) -> Settings {
    Settings::with_proxy_reader(url, Duration::from_secs(timeout), || Some([proxy; 32]))
}

fn fixture_client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn key(value: u8) -> Key {
    Key([value; 32])
}

#[test]
fn transport_identity_uses_origin_without_payload_or_credentials() {
    let a = settings(
        "https://alice:fixture-A@EXAMPLE.invalid:443/v1?key=A",
        30,
        1,
    );
    let b = settings("https://bob:fixture-B@example.invalid/v2?key=B", 30, 1);
    assert_eq!(a.key, b.key);
    assert!(a.key.is_some());
    assert_eq!(format!("{:?}", a.key.unwrap()), "transport:<opaque>");
    for url in [
        "http://example.invalid",
        "https://other.invalid",
        "https://example.invalid:8443",
    ] {
        assert_ne!(a.key, settings(url, 30, 1).key);
    }
    assert_ne!(a.key, settings("https://example.invalid", 31, 1).key);
    assert_ne!(a.key, settings("https://example.invalid", 30, 2).key);
}

#[test]
fn all_literal_loopback_hosts_bypass_proxy_capture() {
    for url in [
        "http://localhost",
        "http://LOCALHOST:9000/v1",
        "http://127.0.0.1",
        "http://127.3.2.1",
        "http://[::1]:9001",
    ] {
        let result = Settings::with_proxy_reader(url, Duration::from_secs(2), || {
            panic!("loopback read proxy")
        });
        assert!(result.loopback);
        assert!(result.key.is_some());
    }
    let remote = settings("http://localhost.example.invalid", 2, 1);
    assert!(!remote.loopback);
}

#[test]
fn invalid_or_unknown_settings_do_not_receive_cache_identity() {
    for url in ["not a url", "file:///fixture", "ftp://example.invalid/file"] {
        assert!(settings(url, 2, 1).key.is_none());
    }
    let unknown =
        Settings::with_proxy_reader("https://example.invalid", Duration::from_secs(2), || None);
    assert!(unknown.key.is_none());
    let pool = ClientPool::new(2);
    let count = Cell::new(0);
    for _ in 0..3 {
        pool.get_or_build(unknown.key, || {
            count.set(count.get() + 1);
            Ok((fixture_client(), true))
        })
        .unwrap();
    }
    assert_eq!(count.get(), 3);
    assert!(pool.cache.lock().unwrap().entries.is_empty());
}

#[test]
fn one_hundred_stable_lookups_build_exactly_once() {
    let pool = ClientPool::new(MAX_CLIENTS);
    let count = Cell::new(0);
    for _ in 0..100 {
        pool.get_or_build(Some(key(1)), || {
            count.set(count.get() + 1);
            Ok((fixture_client(), true))
        })
        .unwrap();
    }
    assert_eq!(count.get(), 1);
    assert_eq!(pool.cache.lock().unwrap().entries.len(), 1);
}

#[test]
fn construction_failure_is_not_cached_and_next_lookup_recovers() {
    let pool = ClientPool::new(2);
    assert!(pool
        .get_or_build(Some(key(1)), || Client::builder()
            .user_agent("\n")
            .build()
            .map(|client| (client, true)))
        .is_err());
    assert!(pool.cache.lock().unwrap().entries.is_empty());
    pool.get_or_build(Some(key(1)), || Ok((fixture_client(), true)))
        .unwrap();
    pool.get_or_build(Some(key(1)), || panic!("recovery did not cache"))
        .unwrap();
}

#[test]
fn configuration_change_during_construction_prevents_publication() {
    let pool = ClientPool::new(2);
    pool.get_or_build(Some(key(1)), || Ok((fixture_client(), false)))
        .unwrap();
    assert!(pool.cache.lock().unwrap().entries.is_empty());
    pool.get_or_build(Some(key(1)), || Ok((fixture_client(), true)))
        .unwrap();
    assert_eq!(pool.cache.lock().unwrap().entries.len(), 1);
}

#[test]
fn cache_is_capacity_bounded_and_evicts_the_least_recently_used() {
    let client = fixture_client();
    let mut cache = Cache::new(MAX_CLIENTS);
    let now = Instant::now();
    for n in 0..MAX_CLIENTS {
        cache.publish_at(
            key(n as u8),
            client.clone(),
            now + Duration::from_millis(n as u64),
        );
    }
    cache.get_at(key(0), now + Duration::from_secs(1));
    let (_, retired) = cache.publish_at(key(100), client, now + Duration::from_secs(2));
    assert_eq!(retired.len(), 1);
    assert_eq!(cache.entries.len(), MAX_CLIENTS);
    assert!(!cache.entries.iter().any(|entry| entry.key == key(1)));
    assert!(cache.entries.iter().any(|entry| entry.key == key(0)));
}

#[test]
fn cache_expiry_and_zero_capacity_keep_no_stale_entry() {
    let client = fixture_client();
    let now = Instant::now();
    let mut cache = Cache::new(2);
    cache.publish_at(key(1), client.clone(), now);
    let (found, retired) = cache.get_at(key(2), now + CLIENT_RETENTION);
    assert!(found.is_none());
    assert_eq!(retired.len(), 1);
    assert!(cache.entries.is_empty());
    let mut zero = Cache::new(0);
    zero.publish_at(key(1), client, now);
    assert!(zero.entries.is_empty());
}

#[test]
fn concurrent_misses_construct_outside_mutex_and_publish_one_entry() {
    let pool = Arc::new(ClientPool::new(2));
    let count = Arc::new(AtomicUsize::new(0));
    // Bounded rendezvous: constructing under the mutex fails rather than hangs.
    let workers = (0..8)
        .map(|_| {
            let pool = pool.clone();
            let count = count.clone();
            thread::spawn(move || {
                pool.get_or_build(Some(key(1)), || {
                    count.fetch_add(1, Ordering::SeqCst);
                    let until = Instant::now() + Duration::from_secs(5);
                    while count.load(Ordering::SeqCst) < 8 {
                        assert!(
                            Instant::now() < until,
                            "constructors blocked under cache mutex"
                        );
                        thread::sleep(Duration::from_millis(2));
                    }
                    Ok((fixture_client(), true))
                })
                .unwrap()
            })
        })
        .collect::<Vec<_>>();
    let clients = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(clients.len(), 8);
    assert_eq!(count.load(Ordering::SeqCst), 8);
    assert_eq!(pool.cache.lock().unwrap().entries.len(), 1);
    pool.get_or_build(Some(key(1)), || panic!("published client missing"))
        .unwrap();
}

#[test]
fn poisoned_cache_falls_back_without_holding_the_poisoned_guard() {
    let pool = Arc::new(ClientPool::new(2));
    let poison = pool.clone();
    assert!(thread::spawn(move || {
        let _guard = poison.cache.lock().unwrap();
        panic!("fixture poison");
    })
    .join()
    .is_err());
    for _ in 0..2 {
        pool.get_or_build(Some(key(1)), || {
            assert!(matches!(
                pool.cache.try_lock(),
                Err(std::sync::TryLockError::Poisoned(_))
            ));
            Ok((fixture_client(), true))
        })
        .unwrap();
    }
    assert!(pool
        .cache
        .lock()
        .err()
        .unwrap()
        .into_inner()
        .entries
        .is_empty());
}

#[test]
fn publication_poison_also_releases_guard_before_returning_client() {
    let pool = ClientPool::new(2);
    pool.get_or_build(Some(key(1)), || {
        assert!(std::panic::catch_unwind(|| {
            let _guard = pool.cache.lock().unwrap();
            panic!("fixture poison");
        })
        .is_err());
        Ok((fixture_client(), true))
    })
    .unwrap();
    assert!(pool
        .cache
        .lock()
        .err()
        .unwrap()
        .into_inner()
        .entries
        .is_empty());
}

struct KeepAlive {
    url: String,
    accepts: Arc<AtomicUsize>,
    worker: Option<thread::JoinHandle<Vec<String>>>,
}

impl KeepAlive {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let accepts = Arc::new(AtomicUsize::new(0));
        let counter = accepts.clone();
        let worker = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < until, "accept timeout");
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            };
            counter.fetch_add(1, Ordering::SeqCst);
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let mut requests = Vec::new();
            for index in 0..2 {
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0, "early EOF");
                    head.push_str(&line);
                    assert!(head.len() < 16 * 1024, "fixture oversized head");
                    if line == "\r\n" {
                        break;
                    }
                }
                let length = head
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                    .unwrap();
                assert!(length <= 64);
                reader.read_exact(&mut vec![0; length]).unwrap();
                requests.push(head.to_ascii_lowercase());
                let connection = if index == 0 { "keep-alive" } else { "close" };
                write!(reader.get_mut(),"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nSet-Cookie: fixture=private\r\nConnection: {connection}\r\n\r\n{{\"ok\":true}}").unwrap();
                reader.get_mut().flush().unwrap();
            }
            requests
        });
        Self {
            url,
            accepts,
            worker: Some(worker),
        }
    }

    fn finish(mut self) -> Vec<String> {
        let requests = self.worker.take().unwrap().join().unwrap();
        assert_eq!(self.accepts.load(Ordering::SeqCst), 1);
        requests
    }
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn post(client: &Client, url: &str, credential: &str) {
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let response = send_request(
        client
            .post(format!("{url}/fixture"))
            .bearer_auth(credential)
            .body("{}"),
    )
    .unwrap();
    assert!(response.status().is_success());
    assert_eq!(read_success_body(response).unwrap(), b"{\"ok\":true}");
}

#[test]
fn gateway_reuses_one_tcp_connection_without_sharing_auth_or_cookies() {
    let fixture = KeepAlive::start();
    let before = CONSTRUCTIONS.load(Ordering::SeqCst);
    let first = upstream_client(&fixture.url).unwrap();
    let after_first = CONSTRUCTIONS.load(Ordering::SeqCst);
    assert!(after_first <= before + 1);
    post(&first, &fixture.url, "fixture-A");
    drop(first);
    let second = upstream_client(&format!("{}/another-path?key=fixture-B", fixture.url)).unwrap();
    assert_eq!(CONSTRUCTIONS.load(Ordering::SeqCst), after_first);
    post(&second, &fixture.url, "fixture-B");
    let requests = fixture.finish();
    assert!(requests[0].contains("authorization: bearer fixture-a\r\n"));
    assert!(requests[1].contains("authorization: bearer fixture-b\r\n"));
    assert!(!requests[1].contains("fixture-a"));
    assert!(!requests
        .iter()
        .any(|request| request.lines().any(|line| line.starts_with("cookie:"))));
}

#[test]
fn eviction_keeps_borrowed_client_and_its_connection_alive() {
    let fixture = KeepAlive::start();
    let pool = ClientPool::new(1);
    let borrowed = pool
        .get_or_build(Some(key(1)), || Ok((fixture_client(), true)))
        .unwrap();
    post(&borrowed, &fixture.url, "fixture-A");
    pool.get_or_build(Some(key(2)), || Ok((fixture_client(), true)))
        .unwrap();
    assert_eq!(pool.cache.lock().unwrap().entries[0].key, key(2));
    post(&borrowed, &fixture.url, "fixture-B");
    assert_eq!(fixture.finish().len(), 2);
}
