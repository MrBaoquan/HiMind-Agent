//! Process-owned supervisor for the existing managed-session inbox. Closing a
//! webview ends observation only; the Host continues admitted queue work.
use crate::capability::service::CapabilityGateway;
use crate::store::local_runs::LocalRunLedger;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tauri::{Emitter, Manager, Wry};

pub(crate) struct Supervisor {
    stopping: Arc<AtomicBool>,
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
    }
}

pub(crate) fn start(
    gateway: CapabilityGateway,
    desktop_attachments: bool,
) -> std::io::Result<Supervisor> {
    let stopping = Arc::new(AtomicBool::new(false));
    let stop = stopping.clone();
    std::thread::Builder::new()
        .name("managed-conversation-queue".into())
        .spawn(move || {
            let mut workers: std::collections::HashMap<String, std::thread::JoinHandle<()>> =
                std::collections::HashMap::new();
            while !stop.load(Ordering::Acquire) {
                let finished: Vec<_> = workers
                    .iter()
                    .filter(|(_, handle)| handle.is_finished())
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in finished {
                    if let Some(handle) = workers.remove(&id) {
                        let _ = handle.join();
                    }
                }
                if workers.len() < 4 {
                    if let Ok(ledger) = LocalRunLedger::open_default() {
                        if let Ok(sessions) = ledger.managed_session_inbox_work(100) {
                            for session_id in sessions {
                                if stop.load(Ordering::Acquire) || workers.len() >= 4 {
                                    break;
                                }
                                if workers.contains_key(&session_id) {
                                    continue;
                                }
                                if let Ok(Some(reference)) =
                                    ledger.get_public_session_binding(&session_id)
                                {
                                    let worker_gateway = gateway.clone();
                                    let path = ledger.path().to_path_buf();
                                    if let Ok(handle) = std::thread::Builder::new()
                                        .name("conversation-session".into())
                                        .spawn(move || {
                                            let ledger = LocalRunLedger::new(path);
                                            let _ = crate::session_service::advance_queued_session(
                                                &ledger,
                                                &reference,
                                                &worker_gateway,
                                                desktop_attachments,
                                            );
                                        })
                                    {
                                        workers.insert(session_id, handle);
                                    }
                                }
                            }
                        }
                    }
                }
                for _ in 0..5 {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            // Provider calls own bounded transport timeouts. On process
            // exit unfinished claims remain durable for reconciliation;
            // do not turn window disposal into provider cancellation.
            for (_, handle) in workers {
                if handle.is_finished() {
                    let _ = handle.join();
                }
            }
        })?;
    Ok(Supervisor { stopping })
}

pub(super) fn plugin(gateway: CapabilityGateway) -> tauri::plugin::TauriPlugin<Wry> {
    tauri::plugin::Builder::new("managed-conversation-queue")
        .setup(move |app, _| {
            app.manage(start(gateway, true)?);
            for (topic, mut updates) in [
                (
                    "managed-conversation-changed",
                    crate::session_service::changes::subscribe(),
                ),
                (
                    "managed-conversation-preview",
                    crate::session_service::changes::preview_updates().subscribe(),
                ),
            ] {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        let session = match updates.recv().await {
                            Ok(session) => Some(session),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        };
                        let _ = app.emit_to("main", topic, session);
                    }
                });
            }
            Ok(())
        })
        .on_event(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(supervisor) = app.try_state::<Supervisor>() {
                    supervisor.stopping.store(true, Ordering::Release);
                }
            }
        })
        .build()
}
