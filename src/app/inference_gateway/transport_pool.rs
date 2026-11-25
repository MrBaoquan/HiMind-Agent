//! Process-local, bounded transport reuse. Request credentials and payloads
//! never enter cache metadata; every request still crosses request_runtime.

use reqwest::Client;
use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_CLIENTS: usize = 16;
const CLIENT_RETENTION: Duration = Duration::from_secs(5 * 60);
const CONNECTION_IDLE: Duration = Duration::from_secs(30);
const MAX_IDLE_PER_HOST: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; 32]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("transport:<opaque>")
    }
}

struct Settings {
    key: Option<Key>,
    loopback: bool,
    timeout: Duration,
}

fn frame(hash: &mut Sha256, value: &[u8]) {
    hash.update((value.len() as u64).to_le_bytes());
    hash.update(value);
}

impl Settings {
    fn capture(url: &str, timeout: Duration) -> Self {
        Self::with_proxy_reader(url, timeout, proxy_fingerprint)
    }

    fn with_proxy_reader(
        url: &str,
        timeout: Duration,
        proxy: impl FnOnce() -> Option<[u8; 32]>,
    ) -> Self {
        let parsed = url::Url::parse(url).ok();
        let loopback = parsed
            .as_ref()
            .and_then(url::Url::host)
            .is_some_and(|host| match host {
                url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
                url::Host::Ipv4(ip) => ip.is_loopback(),
                url::Host::Ipv6(ip) => ip.is_loopback(),
            });
        let mut settings = Self {
            key: None,
            loopback,
            timeout,
        };
        let Some(parsed) =
            parsed.filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        else {
            return settings;
        };
        let Some(proxy) = (if loopback { Some([0; 32]) } else { proxy() }) else {
            return settings;
        };
        let mut hash = Sha256::new();
        frame(&mut hash, b"gateway-transport-v1");
        // Origin excludes path, query, URL user info, model and API key.
        frame(&mut hash, parsed.origin().ascii_serialization().as_bytes());
        frame(&mut hash, &[u8::from(loopback)]);
        frame(&mut hash, &timeout.as_nanos().to_le_bytes());
        frame(&mut hash, &super::CONNECT_TIMEOUT.as_nanos().to_le_bytes());
        frame(&mut hash, &proxy);
        settings.key = Some(Key(hash.finalize().into()));
        settings
    }
}

fn proxy_fingerprint() -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    // Match the locked hyper-util system matcher inputs, including CGI mode.
    // Preserve missing/empty and non-Unicode values without printing them.
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "REQUEST_METHOD",
    ] {
        frame(&mut hash, name.as_bytes());
        match std::env::var_os(name) {
            Some(value) => {
                frame(&mut hash, b"some");
                frame(&mut hash, value.as_encoded_bytes());
            }
            None => frame(&mut hash, b"none"),
        }
    }
    if !hash_system_proxy(&mut hash) {
        return None;
    }
    Some(hash.finalize().into())
}

#[cfg(windows)]
fn hash_system_proxy(hash: &mut Sha256) -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let key = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
    {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            frame(hash, b"registry-missing");
            return true;
        }
        Err(_) => return false,
    };
    for name in ["ProxyEnable", "ProxyServer", "ProxyOverride"] {
        frame(hash, name.as_bytes());
        match key.get_raw_value(name) {
            Ok(value) => {
                frame(hash, &(value.vtype as u32).to_le_bytes());
                frame(hash, &value.bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => frame(hash, b"missing"),
            Err(_) => return false,
        }
    }
    true
}

#[cfg(not(windows))]
fn hash_system_proxy(_hash: &mut Sha256) -> bool {
    // Linux's system matcher uses the environment above. Other platforms can
    // have additional system inputs: retain uncached behavior until captured.
    cfg!(target_os = "linux")
}

struct Entry {
    key: Key,
    client: Client,
    last_used: Instant,
}

struct Cache {
    entries: Vec<Entry>,
    capacity: usize,
}

impl Cache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: Vec::new(),
            capacity,
        }
    }

    fn get_at(&mut self, key: Key, now: Instant) -> (Option<Client>, Vec<Client>) {
        let mut retired = Vec::new();
        let mut index = 0;
        while index < self.entries.len() {
            if now.saturating_duration_since(self.entries[index].last_used) >= CLIENT_RETENTION {
                retired.push(self.entries.swap_remove(index).client);
            } else {
                index += 1;
            }
        }
        let found = self
            .entries
            .iter_mut()
            .find(|entry| entry.key == key)
            .map(|entry| {
                entry.last_used = now;
                entry.client.clone()
            });
        (found, retired)
    }

    fn publish_at(&mut self, key: Key, client: Client, now: Instant) -> (Client, Vec<Client>) {
        let (existing, mut retired) = self.get_at(key, now);
        if let Some(existing) = existing {
            retired.push(client);
            return (existing, retired);
        }
        if self.capacity == 0 {
            return (client, retired);
        }
        if self.entries.len() >= self.capacity {
            let index = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| index)
                .expect("nonempty full cache");
            retired.push(self.entries.swap_remove(index).client);
        }
        let selected = client.clone();
        self.entries.push(Entry {
            key,
            client,
            last_used: now,
        });
        (selected, retired)
    }
}

struct ClientPool {
    cache: Mutex<Cache>,
}

impl ClientPool {
    fn new(capacity: usize) -> Self {
        Self {
            cache: Mutex::new(Cache::new(capacity)),
        }
    }

    fn get_or_build(
        &self,
        key: Option<Key>,
        build: impl FnOnce() -> reqwest::Result<(Client, bool)>,
    ) -> reqwest::Result<Client> {
        let Some(key) = key else {
            return build().map(|(client, _)| client);
        };
        let (cached, retired) = match self.cache.lock() {
            Ok(mut cache) => cache.get_at(key, Instant::now()),
            Err(poisoned) => {
                drop(poisoned);
                return build().map(|(client, _)| client);
            }
        };
        // Construction and retired/race-loser transport destruction stay outside
        // the cache mutex; unrelated origins must not serialize behind them.
        drop(retired);
        if let Some(client) = cached {
            return Ok(client);
        }
        let (client, stable) = build()?;
        if !stable {
            return Ok(client);
        }
        let mut cache = match self.cache.lock() {
            Ok(cache) => cache,
            Err(poisoned) => {
                drop(poisoned);
                return Ok(client);
            }
        };
        let (selected, retired) = cache.publish_at(key, client, Instant::now());
        drop(cache);
        drop(retired);
        Ok(selected)
    }
}

static POOL: OnceLock<ClientPool> = OnceLock::new();
#[cfg(test)]
static CONSTRUCTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn build_client(settings: &Settings) -> reqwest::Result<Client> {
    #[cfg(test)]
    CONSTRUCTIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut builder = Client::builder()
        .dns_resolver(super::transport_dns::resolver())
        .connect_timeout(super::CONNECT_TIMEOUT)
        .timeout(settings.timeout)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .pool_idle_timeout(CONNECTION_IDLE)
        .pool_max_idle_per_host(MAX_IDLE_PER_HOST);
    if settings.loopback {
        builder = builder.no_proxy();
    }
    builder.build()
}

pub(super) fn client(url: &str, timeout: Duration) -> reqwest::Result<Client> {
    let settings = Settings::capture(url, timeout);
    POOL.get_or_init(|| ClientPool::new(MAX_CLIENTS))
        .get_or_build(settings.key, || {
            let client = build_client(&settings)?;
            // Do not publish a construction straddling a visible policy change.
            // A lookup samples current settings again; unknown settings bypass reuse.
            let stable =
                settings.key.is_some() && settings.key == Settings::capture(url, timeout).key;
            Ok((client, stable))
        })
}

#[cfg(test)]
#[path = "transport_pool_tests.rs"]
mod tests;
