//! Live wakeups only. Consumers read the authorized event window by cursor.
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::broadcast;

fn bus() -> &'static broadcast::Sender<String> {
    static BUS: OnceLock<broadcast::Sender<String>> = OnceLock::new();
    BUS.get_or_init(|| broadcast::channel(128).0)
}

pub(crate) fn subscribe() -> broadcast::Receiver<String> {
    bus().subscribe()
}

pub(crate) fn notify(session_id: &str) {
    let _ = bus().send(session_id.to_owned());
}

pub(crate) fn preview_updates() -> &'static broadcast::Sender<String> {
    static PREVIEWS: OnceLock<broadcast::Sender<String>> = OnceLock::new();
    PREVIEWS.get_or_init(|| broadcast::channel(128).0)
}

pub(crate) async fn wait_for_session(
    mut changes: broadcast::Receiver<String>,
    session_id: &str,
    timeout: Duration,
) -> bool {
    tokio::time::timeout(timeout, async {
        loop {
            match changes.recv().await {
                Ok(changed) if changed == session_id => return true,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return false,
            }
        }
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_only_reports_own_session_even_after_unrelated_lag() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (sender, changes) = broadcast::channel(1);
            sender.send("other-1".into()).unwrap();
            sender.send("other-2".into()).unwrap();
            assert!(!wait_for_session(changes, "owned", Duration::from_millis(10)).await);

            let changes = sender.subscribe();
            sender.send("owned".into()).unwrap();
            assert!(wait_for_session(changes, "owned", Duration::from_millis(100)).await);
        });
    }
}
