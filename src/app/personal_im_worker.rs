//! Desktop receiver ownership. Explicit local activation creates work.

use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex, OnceLock, Weak},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::{
    future::{select, Either},
    pin_mut,
};
use serde::Serialize;
use tokio::sync::watch;

use crate::{
    capability::service::CapabilityGateway,
    channels::{
        credentials::ChannelSecretStore,
        local_identity::{self, LocalChannelIdentity},
        providers::weixin::WeixinUpdateClient,
        weixin_delivery::WeixinDelivery,
        weixin_receive::{WeixinReceiveError, WeixinReceiver},
        weixin_work::WeixinWork,
    },
    store::{
        local_runs::{weixin_provisioning::WeixinActivation, LocalRunLedger},
        paths::agent_home,
    },
};

const LEASE_SECONDS: i64 = 180;
const EXIT_WAIT: Duration = Duration::from_secs(3);
const DISCOVERY_DELAY: Duration = Duration::from_secs(5);
const PROCESS_DELAY: Duration = Duration::from_secs(1);
const FIRST_FAILURE_DELAY: Duration = Duration::from_secs(5);
const MAX_FAILURE_DELAY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct WeixinReceiveHealth {
    last_success_at: Option<i64>,
    last_failure_at: Option<i64>,
    retry_at: Option<i64>,
}

impl WeixinReceiveHealth {
    fn record<T>(
        &mut self,
        result: &Result<T, WeixinReceiveError>,
        observed_at: i64,
        retry_delay: Duration,
    ) {
        if observed_at < 0 {
            return;
        }
        match result {
            Ok(_) => {
                self.last_success_at = Some(observed_at);
                self.retry_at = None;
            }
            Err(WeixinReceiveError::AuthorizationExpired) => {}
            Err(_) => {
                self.last_failure_at = Some(observed_at);
                self.retry_at = Some(observed_at.saturating_add(retry_delay.as_secs() as i64));
            }
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct WeixinReceiveKey {
    installation_id: String,
    local_principal_id: String,
    instance_id: String,
    generation: u64,
}

impl WeixinReceiveKey {
    fn new(identity: &LocalChannelIdentity, activation: &WeixinActivation) -> Self {
        Self {
            installation_id: identity.installation_id.clone(),
            local_principal_id: identity.local_principal_id.clone(),
            instance_id: activation.instance_id.clone(),
            generation: activation.generation,
        }
    }
}

#[derive(Default)]
struct WeixinReceiveObservations {
    routes: Mutex<HashMap<WeixinReceiveKey, Weak<Mutex<WeixinReceiveHealth>>>>,
}

impl WeixinReceiveObservations {
    fn start(
        &self,
        identity: &LocalChannelIdentity,
        activation: &WeixinActivation,
    ) -> Arc<Mutex<WeixinReceiveHealth>> {
        let observation = Arc::new(Mutex::new(WeixinReceiveHealth::default()));
        if let Ok(mut routes) = self.routes.lock() {
            routes.retain(|_, previous| previous.strong_count() > 0);
            routes.insert(
                WeixinReceiveKey::new(identity, activation),
                Arc::downgrade(&observation),
            );
        }
        observation
    }

    fn snapshot(
        &self,
        identity: &LocalChannelIdentity,
        activation: &WeixinActivation,
    ) -> Option<WeixinReceiveHealth> {
        let key = WeixinReceiveKey::new(identity, activation);
        let current = self.routes.lock().ok()?.get(&key)?.upgrade()?;
        let snapshot = *current.lock().ok()?;
        Some(snapshot)
    }
}

fn receive_observations() -> &'static WeixinReceiveObservations {
    static OBSERVATIONS: OnceLock<WeixinReceiveObservations> = OnceLock::new();
    OBSERVATIONS.get_or_init(WeixinReceiveObservations::default)
}

pub(super) fn receive_health(
    identity: &LocalChannelIdentity,
    activation: &WeixinActivation,
) -> Option<WeixinReceiveHealth> {
    receive_observations().snapshot(identity, activation)
}

pub(super) fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_secs()).ok())
        .unwrap_or(-1)
}

pub(super) struct ReceiverSupervisor {
    stop: watch::Sender<bool>,
    exited: Mutex<mpsc::Receiver<()>>,
}

impl ReceiverSupervisor {
    pub(super) fn stop_for_exit(&self) {
        self.stop.send_replace(true);
        if let Ok(exited) = self.exited.lock() {
            // An in-flight dispatch may outlive this budget. Only its own
            // worker may release the lease; process exit then uses the TTL.
            let _ = exited.recv_timeout(EXIT_WAIT);
        }
    }
}

fn stopping(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

async fn wait_for_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|requested| *requested).await;
}

fn sleep_or_stop(stop: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(delay, wait_for_stop(stop))
            .await
            .is_ok()
    })
}

async fn until_stop<T>(
    stop: &mut watch::Receiver<bool>,
    operation: impl std::future::Future<Output = T>,
) -> Option<T> {
    let shutdown = wait_for_stop(stop);
    pin_mut!(shutdown, operation);
    match select(shutdown, operation).await {
        Either::Left(_) => None,
        Either::Right((result, _)) => Some(result),
    }
}

pub(super) fn start(gateway: CapabilityGateway) -> std::io::Result<ReceiverSupervisor> {
    let (signal, mut stop) = watch::channel(false);
    let (exit_notice, exited) = mpsc::channel();
    thread::Builder::new()
        .name("personal-im-supervisor".into())
        .spawn(move || {
            let root = agent_home();
            let mut accounts = HashMap::<String, thread::JoinHandle<()>>::new();
            while !stopping(&stop) {
                accounts.retain(|_, thread| !thread.is_finished());
                if let Ok(Some(identity)) = local_identity::load(&root) {
                    if let Ok(ledger) = LocalRunLedger::open_default() {
                        let secrets = ChannelSecretStore::default();
                        if let Ok(pending) = ledger.list_weixin_pending_credential_cleanup(
                            &identity.installation_id,
                            &identity.local_principal_id,
                            32,
                        ) {
                            for retired in pending {
                                if stopping(&stop) {
                                    break;
                                }
                                if secrets.retire_instance(&retired).is_ok() {
                                    let _ = ledger.complete_weixin_credential_cleanup(
                                        &retired,
                                        &identity.installation_id,
                                        &identity.local_principal_id,
                                        now_seconds(),
                                    );
                                }
                            }
                        }
                        if let Ok(routes) = ledger.list_weixin_active_routes(
                            &identity.installation_id,
                            &identity.local_principal_id,
                            32,
                            &secrets,
                        ) {
                            for route in routes {
                                if stopping(&stop) {
                                    break;
                                }
                                let activation = route.activation;
                                if accounts.contains_key(&activation.instance_id) {
                                    continue;
                                }
                                let key = activation.instance_id.clone();
                                let gateway = gateway.clone();
                                let ledger = ledger.clone();
                                let identity = identity.clone();
                                let account_stop = stop.clone();
                                if let Ok(handle) = thread::Builder::new()
                                    .name("personal-weixin-receiver".into())
                                    .spawn(move || {
                                        run_account(
                                            ledger,
                                            identity,
                                            gateway,
                                            activation,
                                            account_stop,
                                        );
                                    })
                                {
                                    accounts.insert(key, handle);
                                }
                            }
                        }
                    }
                }
                if sleep_or_stop(&mut stop, DISCOVERY_DELAY) {
                    break;
                }
            }
            for (_, account) in accounts {
                let _ = account.join();
            }
            let _ = exit_notice.send(());
        })?;
    Ok(ReceiverSupervisor {
        stop: signal,
        exited: Mutex::new(exited),
    })
}

fn run_account(
    ledger: LocalRunLedger,
    identity: LocalChannelIdentity,
    gateway: CapabilityGateway,
    activation: WeixinActivation,
    mut stop: watch::Receiver<bool>,
) {
    if stopping(&stop) {
        return;
    }
    let secrets = ChannelSecretStore::default();
    let Ok(work) = WeixinWork::new(&ledger, &secrets, &gateway, &identity) else {
        return;
    };
    let receiver = WeixinReceiver::new(&ledger, &secrets);
    let delivery = WeixinDelivery::new(&ledger, &secrets);
    let owner = format!("personal-loop-{:032x}", rand::random::<u128>());
    let Ok(mut lease) = ledger.acquire_channel_receiver(
        &activation.instance_id,
        activation.generation,
        &owner,
        now_seconds(),
        LEASE_SECONDS,
    ) else {
        return;
    };
    if stopping(&stop) || delivery.recover_startup(&lease, now_seconds()).is_err() {
        let _ = ledger.release_channel_receiver(&lease, now_seconds());
        return;
    }
    let observation = receive_observations().start(&identity, &activation);
    let mut failure_delay = FIRST_FAILURE_DELAY;
    while !stopping(&stop) {
        if !ledger
            .weixin_active_route(
                &activation.instance_id,
                &identity.installation_id,
                &identity.local_principal_id,
                activation.generation,
                &secrets,
            )
            .is_ok_and(|value| value.is_some())
        {
            break;
        }
        let now = now_seconds();
        if lease.expires_at.saturating_sub(now) < 120 {
            let Ok(renewed) = ledger.renew_channel_receiver(&lease, now, LEASE_SECONDS) else {
                return;
            };
            lease = renewed;
        }
        let progress = work.step(&lease, now_seconds, || stopping(&stop));
        if stopping(&stop) {
            break;
        }
        // A pending native turn can occupy the first inbox row until it ends.
        // Keep receiving while that turn runs so an exact control event can
        // enter the same durable inbox through the original account lease.
        let received = receiver.poll_once(
            &identity,
            &lease,
            now_seconds,
            !matches!(progress, Ok(false)),
            |token, cursor, timeout| {
                tauri::async_runtime::block_on(async {
                    until_stop(&mut stop, async {
                        WeixinUpdateClient::official(token)?
                            .get_updates(cursor, timeout)
                            .await
                    })
                    .await
                    .transpose()
                })
            },
        );
        if stopping(&stop) {
            break;
        }
        if let Ok(mut health) = observation.lock() {
            health.record(&received, now_seconds(), failure_delay);
        }
        if matches!(received, Err(WeixinReceiveError::AuthorizationExpired)) {
            break;
        }
        let delay = if progress.is_ok() && received.is_ok() {
            failure_delay = FIRST_FAILURE_DELAY;
            PROCESS_DELAY
        } else {
            let delay = failure_delay;
            failure_delay = (failure_delay * 2).min(MAX_FAILURE_DELAY);
            delay
        };
        if sleep_or_stop(&mut stop, delay) {
            break;
        }
    }
    let _ = ledger.release_channel_receiver(&lease, now_seconds());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(installation: &str, principal: &str) -> LocalChannelIdentity {
        LocalChannelIdentity {
            installation_id: installation.into(),
            local_principal_id: principal.into(),
        }
    }

    fn activation(instance: &str, generation: u64) -> WeixinActivation {
        WeixinActivation {
            instance_id: instance.into(),
            generation,
            managed_session_id: "managed:test-session".into(),
        }
    }

    #[test]
    fn shutdown_drops_in_flight_poll_and_wakes_retry_wait() {
        struct Probe(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

        let (signal, mut poll_stop) = watch::channel(false);
        let mut retry_stop = signal.subscribe();
        let (started, start_rx) = mpsc::channel();
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = Probe(dropped.clone());
        let poll = thread::spawn(move || {
            tauri::async_runtime::block_on(until_stop(&mut poll_stop, async {
                let _probe = probe;
                started.send(()).unwrap();
                std::future::pending::<()>().await;
            }))
        });
        let retry = thread::spawn(move || sleep_or_stop(&mut retry_stop, MAX_FAILURE_DELAY));

        start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!dropped.load(std::sync::atomic::Ordering::SeqCst));
        signal.send_replace(true);
        assert_eq!(poll.join().unwrap(), None);
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        assert!(retry.join().unwrap());
    }

    #[test]
    fn receive_health_retains_failure_after_success_and_serializes_only_times() {
        let mut health = WeixinReceiveHealth::default();
        assert_eq!(
            serde_json::to_value(health).unwrap(),
            serde_json::json!({"last_success_at":null,"last_failure_at":null,"retry_at":null})
        );

        health.record(
            &Err::<(), _>(WeixinReceiveError::RouteUnavailable),
            1_760_000_010,
            FIRST_FAILURE_DELAY,
        );
        assert_eq!(health.last_failure_at, Some(1_760_000_010));
        assert_eq!(health.retry_at, Some(1_760_000_015));

        health.record(
            &Ok::<(), WeixinReceiveError>(()),
            1_760_000_020,
            PROCESS_DELAY,
        );
        assert_eq!(health.last_success_at, Some(1_760_000_020));
        assert_eq!(health.last_failure_at, Some(1_760_000_010));
        assert_eq!(health.retry_at, None);
        assert_eq!(
            serde_json::to_value(health).unwrap(),
            serde_json::json!({
                "last_success_at":1_760_000_020,
                "last_failure_at":1_760_000_010,
                "retry_at":null
            })
        );
    }

    #[test]
    fn receive_health_is_scoped_to_owner_generation_and_live_worker() {
        let registry = WeixinReceiveObservations::default();
        let owner = identity("installation:a", "principal:a");
        let active_route = activation("instance:a", 7);
        let live = registry.start(&owner, &active_route);
        live.lock().unwrap().last_success_at = Some(1_760_000_000);

        assert_eq!(
            registry
                .snapshot(&owner, &active_route)
                .unwrap()
                .last_success_at,
            Some(1_760_000_000)
        );
        assert!(registry
            .snapshot(&identity("installation:b", "principal:a"), &active_route)
            .is_none());
        assert!(registry
            .snapshot(&identity("installation:a", "principal:b"), &active_route)
            .is_none());
        assert!(registry
            .snapshot(&owner, &activation("instance:a", 8))
            .is_none());

        drop(live);
        assert!(registry.snapshot(&owner, &active_route).is_none());
    }

    #[test]
    fn reconnect_starts_a_fresh_health_observation_for_the_same_route_generation() {
        let registry = WeixinReceiveObservations::default();
        let owner = identity("installation:a", "principal:a");
        let active_route = activation("instance:a", 7);
        let previous_worker = registry.start(&owner, &active_route);
        previous_worker.lock().unwrap().last_failure_at = Some(1_760_000_010);
        drop(previous_worker);

        let reconnected_worker = registry.start(&owner, &active_route);
        assert_eq!(
            registry.snapshot(&owner, &active_route),
            Some(WeixinReceiveHealth::default())
        );
        drop(reconnected_worker);
        assert!(registry.snapshot(&owner, &active_route).is_none());
    }

    #[test]
    fn authorization_expiry_does_not_report_a_retry_state() {
        let mut health = WeixinReceiveHealth {
            last_success_at: Some(1_760_000_000),
            last_failure_at: None,
            retry_at: None,
        };
        health.record(
            &Err::<(), _>(WeixinReceiveError::AuthorizationExpired),
            1_760_000_010,
            FIRST_FAILURE_DELAY,
        );
        assert_eq!(health.last_success_at, Some(1_760_000_000));
        assert_eq!(health.last_failure_at, None);
        assert_eq!(health.retry_at, None);
    }
}
